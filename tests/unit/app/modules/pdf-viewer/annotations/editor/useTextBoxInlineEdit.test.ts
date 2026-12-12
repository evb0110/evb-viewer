import { afterEach, describe, expect, it, vi } from 'vitest';
import { computed, effectScope, ref } from 'vue';
import type { ITextBoxEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { useTextBoxInlineEdit } from '@app/modules/pdf-viewer/annotations/editor/useTextBoxInlineEdit';
import { requirePageIndex } from '@contracts/pageNumbers';

const entity = ref<ITextBoxEntity>({
    kind: 'text-box',
    identity: { id: 'text-box' as ITextBoxEntity['identity']['id'] },
    pageIndex: requirePageIndex(0),
    revision: 1,
    persistedRevision: 1,
    deleted: false,
    createdAt: null,
    modifiedAt: null,
    author: null,
    text: 'before',
    rect: {
        left: 0.1,
        top: 0.1,
        width: 0.3,
        height: 0.1,
    },
    rotation: 0,
    fontSize: 14,
    color: '#111827',
});

describe('useTextBoxInlineEdit', () => {
    const scopes = new Set<ReturnType<typeof effectScope>>();

    afterEach(() => {
        scopes.forEach((scope) => scope.stop());
        scopes.clear();
        entity.value = {
            ...entity.value,
            text: 'before',
        };
    });

    it('commits normalized editor text once on blur', async () => {
        const editing = ref(false);
        const commit = vi.fn();
        const cancel = vi.fn();
        const scope = effectScope();
        scopes.add(scope);
        const editor = scope.run(() =>
            useTextBoxInlineEdit({
                entity: computed(() => entity.value),
                editing,
                onCommit: commit,
                onCancel: cancel,
            }),
        )!;

        editing.value = true;
        await Promise.resolve();
        const element = { textContent: 'after\u200B' } as HTMLElement;
        editor.editorRef.value = element;
        editor.handleInput({ currentTarget: element });
        editor.handleBlur();
        editor.handleBlur();

        expect(commit).toHaveBeenCalledOnce();
        expect(commit).toHaveBeenCalledWith('after', { restoreFocus: false });
        expect(cancel).not.toHaveBeenCalled();
    });

    it('retains newer input after a pending commit fails, then commits that input on the next action', async () => {
        const editing = ref(true);
        let protection = Promise.withResolvers<undefined>();
        const scope = effectScope();
        scopes.add(scope);
        const editor = scope.run(() =>
            useTextBoxInlineEdit({
                entity: computed(() => entity.value),
                editing,
                onCommit: async (text) => {
                    await protection.promise;
                    entity.value = {
                        ...entity.value,
                        text,
                    };
                    editing.value = false;
                },
                onCancel: vi.fn(),
            }),
        )!;
        editor.handleInput({ currentTarget: { textContent: 'First' } as HTMLElement });
        const committing = editor.commit();
        editor.handleInput({ currentTarget: { textContent: 'Newer' } as HTMLElement });
        expect(editor.draftText.value).toBe('Newer');
        expect(entity.value.text).toBe('before');
        expect(editing.value).toBe(true);
        const rejected = expect(committing).rejects.toThrow('Capture failed');
        protection.reject(new Error('Capture failed'));
        await rejected;
        expect(editor.draftText.value).toBe('Newer');
        expect(entity.value.text).toBe('before');
        expect(editing.value).toBe(true);
        protection = Promise.withResolvers<undefined>();
        const retrying = editor.commit();
        protection.resolve(undefined);
        await retrying;
        expect(entity.value.text).toBe('Newer');
        expect(editing.value).toBe(false);
    });

    it('keeps accepted input when Escape arrives during completion', async () => {
        const editing = ref(true);
        const publication = Promise.withResolvers<undefined>();
        const scope = effectScope();
        scopes.add(scope);
        const editor = scope.run(() =>
            useTextBoxInlineEdit({
                entity: computed(() => entity.value),
                editing,
                onCommit: async (text) => {
                    await publication.promise;
                    entity.value = {
                        ...entity.value,
                        text,
                    };
                    editing.value = false;
                },
                onCancel: () => {
                    editing.value = false;
                },
            }),
        )!;
        editor.handleInput({ currentTarget: { textContent: 'Accepted' } as HTMLElement });
        const completing = editor.commit();
        editor.handleKeydown({
            key: 'Escape',
            ctrlKey: false,
            metaKey: false,
            preventDefault: vi.fn(),
        });
        expect(editing.value).toBe(true);
        publication.resolve(undefined);
        await completing;
        expect(entity.value.text).toBe('Accepted');
        expect(editing.value).toBe(false);
    });
});
