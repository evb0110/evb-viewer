// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, expect, it, vi } from 'vitest';
import { effectScope, nextTick, ref } from 'vue';
import { AnnotationApplication } from '@app/modules/pdf-viewer/annotations/annotationApplication';
import {
    asAnnotationId,
    type AnnotationEntity,
    type INoteEntity,
} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { useAnnotationNoteWindows } from '@app/modules/workspace-shell/composables/useAnnotationNoteWindows';
import { unmountAnnotationCommentsLists } from '@tests/helpers/pdfAnnotationCommentsListHarness';
import { requirePageIndex } from '@contracts/pageNumbers';

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string) => key,
        locale: { value: 'en' },
    }),
}));

afterEach(unmountAnnotationCommentsLists);

const rect = {
    left: 0.1,
    top: 0.2,
    width: 0.3,
    height: 0.1,
};

function note(id = 'note-1'): INoteEntity {
    return {
        identity: { id: asAnnotationId(id) },
        pageIndex: requirePageIndex(0),
        revision: 0,
        persistedRevision: 0,
        deleted: false,
        createdAt: null,
        modifiedAt: null,
        author: 'Original Author',
        kind: 'note',
        position: rect,
        contents: 'Before',
        color: '#ff0000',
        open: false,
        replies: [],
    };
}

function applicationWith(entity: AnnotationEntity) {
    const application = new AnnotationApplication('projection-test');
    application.store.replaceFromDocument([entity], []);
    return application;
}

// What the document owner derives from its store: live summaries and tombstones.
function storeProjection(application: AnnotationApplication) {
    const comments = ref([...application.listCommentSummaries()]);
    const deletedAnnotationIds = ref<ReadonlySet<string>>(new Set(application.store.deletedAnnotationIds()));
    const unsubscribe = application.store.subscribe((snapshotIncludingDeleted) => {
        comments.value = [...application.listCommentSummaries(snapshotIncludingDeleted)];
        deletedAnnotationIds.value = new Set(application.store.deletedAnnotationIds());
    });
    return {
        comments,
        deletedAnnotationIds,
        unsubscribe,
    };
}

function noteWindows(application = applicationWith(note())) {
    const projection = storeProjection(application);
    const { comments, unsubscribe } = projection;
    const scope = effectScope();
    const windows = scope.run(() =>
        useAnnotationNoteWindows({
            documentAnnotations: projection,
            updateAnnotationCommentInViewer: (id, contents) => Boolean(application.store.updateNote(id, { contents })),
        }),
    )!;
    return {
        application,
        comments,
        windows,
        dispose() {
            scope.stop();
            unsubscribe();
        },
    };
}

it('preserves an uncommitted draft while tracking the newer canonical text and color', async () => {
    const harness = noteWindows();
    try {
        harness.windows.handleOpenAnnotationNote(harness.application.listCommentSummaries()[0]!);
        harness.windows.updateAnnotationNoteText('note-1', 'Uncommitted');
        harness.application.store.updateNote(asAnnotationId('note-1'), {
            contents: 'External',
            color: '#00ff00',
        });
        await nextTick();
        expect(harness.windows.findAnnotationNoteWindow('note-1')).toMatchObject({
            draftText: 'Uncommitted',
            dirty: true,
            color: '#00ff00',
        });
        expect(harness.application.listCommentSummaries()[0]?.text).toBe('External');
    } finally {
        harness.dispose();
    }
});

it('keeps a dirty draft and rebases a clean one when the document is read again', async () => {
    const application = applicationWith(note());
    application.store.replaceFromDocument(
        [
            note(),
            {
                ...note('note-2'),
                contents: 'Before 2',
            },
        ],
        [],
    );
    const harness = noteWindows(application);
    try {
        application.listCommentSummaries().forEach((comment) => harness.windows.handleOpenAnnotationNote(comment));
        harness.windows.updateAnnotationNoteText('note-1', 'Typed during the read');
        application.store.replaceFromDocument(
            [
                {
                    ...note(),
                    contents: 'Read again',
                },
                {
                    ...note('note-2'),
                    contents: 'Read again 2',
                },
            ],
            [],
        );
        await nextTick();
        expect(harness.windows.sortedAnnotationNoteWindows.value).toEqual([
            expect.objectContaining({
                annotationId: 'note-1',
                draftText: 'Typed during the read',
                dirty: true,
            }),
            expect.objectContaining({
                annotationId: 'note-2',
                draftText: 'Read again 2',
                dirty: false,
            }),
        ]);
    } finally {
        harness.dispose();
    }
});

it.each(['delete', 'undo-creation'] as const)('closes a dirty window on definitive canonical %s', async (operation) => {
    const application = new AnnotationApplication('canonical-deletion');
    application.store.createNote({
        ...note(),
        persistedRevision: -1,
    });
    const harness = noteWindows(application);
    const original = application.listCommentSummaries()[0]!;
    try {
        harness.windows.handleOpenAnnotationNote(original);
        harness.windows.updateAnnotationNoteText('note-1', 'Uncommitted draft');
        if (operation === 'delete') {
            application.store.delete(asAnnotationId('note-1'));
        } else {
            application.store.undo();
        }
        await nextTick();
        expect(harness.windows.annotationNoteWindows.value).toHaveLength(0);
        await expect(harness.windows.persistAllAnnotationNotes()).resolves.toBe(true);
        harness.windows.handleOpenAnnotationNote(original);
        expect(harness.windows.annotationNoteWindows.value).toHaveLength(0);
        expect(application.listCommentSummaries()).toHaveLength(0);
    } finally {
        harness.dispose();
    }
});

it('preserves a dirty window through an empty loading projection without a canonical deletion', async () => {
    const harness = noteWindows();
    try {
        harness.windows.handleOpenAnnotationNote(harness.application.listCommentSummaries()[0]!);
        harness.windows.updateAnnotationNoteText('note-1', 'Uncommitted draft');
        harness.comments.value = [];
        await nextTick();
        expect(harness.windows.findAnnotationNoteWindow('note-1')?.draftText).toBe('Uncommitted draft');
        harness.comments.value = [...harness.application.listCommentSummaries()];
        await nextTick();
        expect(harness.windows.findAnnotationNoteWindow('note-1')).toMatchObject({
            draftText: 'Uncommitted draft',
            dirty: true,
        });
    } finally {
        harness.dispose();
    }
});

it('does not reopen a deleted window when its pending save settles', async () => {
    const application = applicationWith(note());
    const projection = storeProjection(application);
    const { comments, unsubscribe } = projection;
    const scope = effectScope();
    let settle!: (value: boolean) => void;
    const windows = scope.run(() =>
        useAnnotationNoteWindows({
            documentAnnotations: projection,
            updateAnnotationCommentInViewer: () =>
                new Promise<boolean>((resolve) => {
                    settle = resolve;
                }),
        }),
    )!;
    try {
        windows.handleOpenAnnotationNote(comments.value[0]!);
        windows.updateAnnotationNoteText('note-1', 'Pending');
        const pending = windows.persistAnnotationNote('note-1');
        application.store.delete(asAnnotationId('note-1'));
        await nextTick();
        expect(windows.annotationNoteWindows.value).toHaveLength(0);
        expect(windows.isAnyAnnotationNoteSaving.value).toBe(false);
        settle(true);
        await pending;
        expect(windows.annotationNoteWindows.value).toHaveLength(0);
        expect(application.listCommentSummaries()).toHaveLength(0);
    } finally {
        scope.stop();
        unsubscribe();
    }
});
