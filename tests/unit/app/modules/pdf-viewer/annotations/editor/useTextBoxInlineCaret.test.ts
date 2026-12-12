// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { computed, effectScope, nextTick, ref } from 'vue';
import { useTextBoxInlineEdit } from '@app/modules/pdf-viewer/annotations/editor/useTextBoxInlineEdit';
import { asAnnotationId, type ITextBoxEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { requirePageIndex } from '@contracts/pageNumbers';

describe('text box caret ownership', () => {
    const scopes: Array<ReturnType<typeof effectScope>> = [];
    afterEach(() => {
        scopes.splice(0).forEach((scope) => scope.stop());
        document.body.replaceChildren();
        vi.restoreAllMocks();
        Reflect.deleteProperty(document, 'caretPositionFromPoint');
    });

    async function start(point?: { clientX: number; clientY: number }) {
        const entity: ITextBoxEntity = {
            kind: 'text-box',
            identity: { id: asAnnotationId('caret') },
            pageIndex: requirePageIndex(0),
            revision: 0,
            persistedRevision: 0,
            deleted: false,
            createdAt: null,
            modifiedAt: null,
            author: null,
            text: 'existing words',
            rect: {
                left: 0,
                top: 0,
                width: 0.3,
                height: 0.1,
            },
            rotation: 0,
            fontSize: 14,
            color: '#000000',
        };
        const scope = effectScope();
        scopes.push(scope);
        const commit = vi.fn();
        const editing = ref(true);
        const editor = scope.run(() =>
            useTextBoxInlineEdit({
                entity: computed(() => entity),
                editing,
                caretPoint: ref(point ?? null),
                onCommit: commit,
                onCancel: vi.fn(),
            }),
        )!;
        const element = document.createElement('div');
        element.contentEditable = 'true';
        element.tabIndex = 0;
        document.body.append(element);
        editor.editorRef.value = element;
        await nextTick();
        return {
            element,
            editor,
            commit,
        };
    }

    it('preserves the focused draft and selected text when completion fails', async () => {
        const { element, editor, commit } = await start();
        const publication = Promise.withResolvers<undefined>();
        commit.mockImplementation(() => publication.promise);
        element.textContent = 'Corrected text';
        editor.handleInput({ currentTarget: element });
        const completing = expect(editor.commit()).rejects.toThrow('Appearance unavailable');
        const selection = window.getSelection()!;
        const range = document.createRange();
        range.selectNodeContents(element);
        selection.removeAllRanges();
        selection.addRange(range);
        expect(selection.toString()).toBe('Corrected text');
        publication.reject(new Error('Appearance unavailable'));
        await completing;
        await nextTick();
        expect(document.activeElement).toBe(element);
        expect(element.textContent).toBe('Corrected text');
        expect(selection.toString()).toBe('Corrected text');
    });

    it('accepts the latest visible draft after pending fonts settle', async () => {
        const ready = Promise.withResolvers<FontFaceSet>();
        const fonts = Object.getOwnPropertyDescriptor(document, 'fonts');
        Object.defineProperty(document, 'fonts', {
            configurable: true,
            value: { ready: ready.promise },
        });
        try {
            const { element, editor, commit } = await start();
            const accepted = document.createElement('output');
            document.body.append(accepted);
            commit.mockImplementation((text: string) => {
                accepted.textContent = text;
            });
            element.textContent = 'Before fonts';
            editor.handleInput({ currentTarget: element });
            const completing = editor.commit();
            await nextTick();
            expect(accepted.textContent).toBe('');
            expect(document.activeElement).toBe(element);
            element.textContent = 'After fonts';
            editor.handleInput({ currentTarget: element });
            const selection = window.getSelection()!;
            const range = document.createRange();
            range.selectNodeContents(element);
            selection.removeAllRanges();
            selection.addRange(range);
            ready.resolve(document.fonts);
            await completing;
            expect(accepted.textContent).toBe('After fonts');
            expect(element.textContent).toBe('After fonts');
            expect(selection.toString()).toBe('After fonts');
        } finally {
            if (fonts) {
                Object.defineProperty(document, 'fonts', fonts);
            } else {
                Reflect.deleteProperty(document, 'fonts');
            }
        }
    });
});
