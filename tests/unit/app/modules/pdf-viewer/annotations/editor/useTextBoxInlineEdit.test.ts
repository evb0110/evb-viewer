import {afterEach, describe, expect, it, vi} from 'vitest';
import {computed, effectScope, ref} from 'vue';
import type {ITextBoxEntity} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import {useTextBoxInlineEdit} from '@app/modules/pdf-viewer/annotations/editor/useTextBoxInlineEdit';
import {requirePageIndex} from '@contracts/pageNumbers';

const entity = ref<ITextBoxEntity>({
    kind: 'text-box',
    identity: {id: 'text-box' as ITextBoxEntity['identity']['id']},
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
        const element = {textContent: 'after\u200B'} as HTMLElement;
        editor.editorRef.value = element;
        editor.handleInput({currentTarget: element});
        editor.handleBlur();
        editor.handleBlur();

        expect(commit).toHaveBeenCalledOnce();
        expect(commit).toHaveBeenCalledWith('after', {restoreFocus: false});
        expect(cancel).not.toHaveBeenCalled();
    });

    it('cancels on Escape and does not commit the following blur', async () => {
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
        editor.handleKeydown({
            key: 'Escape',
            ctrlKey: false,
            metaKey: false,
            preventDefault: vi.fn(),
        });
        editor.handleBlur();

        expect(cancel).toHaveBeenCalledOnce();
        expect(commit).not.toHaveBeenCalled();
    });

    it('requires exact modifiers for Escape cancel and Cmd/Ctrl+Enter commit', async () => {
        const editing = ref(true);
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
        await Promise.resolve();

        for (const event of [
            {key: 'Escape', ctrlKey: false, metaKey: false, shiftKey: true},
            {key: 'Escape', ctrlKey: false, metaKey: true},
            {key: 'Escape', ctrlKey: false, metaKey: false, altKey: true},
            {key: 'Enter', ctrlKey: false, metaKey: true, shiftKey: true},
            {key: 'Enter', ctrlKey: true, metaKey: false, altKey: true},
            {key: 'Enter', ctrlKey: true, metaKey: true},
        ]) {
            const preventDefault = vi.fn();
            editor.handleKeydown({
                ...event,
                preventDefault,
            });
            expect(preventDefault).not.toHaveBeenCalled();
        }
        expect(cancel).not.toHaveBeenCalled();
        expect(commit).not.toHaveBeenCalled();

        const preventDefault = vi.fn();
        editor.handleKeydown({
            key: 'Enter',
            ctrlKey: false,
            metaKey: true,
            preventDefault,
        });
        expect(preventDefault).toHaveBeenCalledOnce();
        expect(commit).toHaveBeenCalledWith('before', {restoreFocus: true});
    });
    it('retains the latest completed input while ignoring an IME composition update', async () => {
        const editing = ref(true);
        const scope = effectScope();
        scopes.add(scope);
        const editor = scope.run(() =>
            useTextBoxInlineEdit({
                entity: computed(() => entity.value),
                editing,
                onCommit: vi.fn(),
                onCancel: vi.fn(),
            }),
        )!;
        await Promise.resolve();
        const element = {textContent: 'composition'} as HTMLElement;
        editor.editorRef.value = element;
        editor.handleInput({
            currentTarget: element,
            isComposing: true,
        });
        expect(editor.draftText.value).toBe('before');
        editor.handleInput({
            currentTarget: element,
            isComposing: false,
        });
        expect(editor.draftText.value).toBe('composition');
    });

    it('initializes a restored editor from its pending draft without changing the entity', async () => {
        const editing = ref(false);
        const recoveredDraftText = ref<string | null>('restored text');
        const scope = effectScope();
        scopes.add(scope);
        const editor = scope.run(() =>
            useTextBoxInlineEdit({
                entity: computed(() => entity.value),
                editing,
                recoveredDraftText,
                onCommit: vi.fn(),
                onCancel: vi.fn(),
            }),
        )!;
        editing.value = true;
        await Promise.resolve();

        expect(editor.draftText.value).toBe('restored text');
        expect(entity.value.text).toBe('before');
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
        editor.handleInput({currentTarget: {textContent: 'First'} as HTMLElement});
        const committing = editor.commit();
        editor.handleInput({currentTarget: {textContent: 'Newer'} as HTMLElement});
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
        editor.handleInput({currentTarget: {textContent: 'Accepted'} as HTMLElement});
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

    it('retains the editable draft after failed cancellation and allows another Escape', async () => {
        const editing = ref(true);
        let restoration = Promise.withResolvers<undefined>();
        const scope = effectScope();
        scopes.add(scope);
        const editor = scope.run(() =>
            useTextBoxInlineEdit({
                entity: computed(() => entity.value),
                editing,
                onCommit: (text) => {
                    entity.value = {
                        ...entity.value,
                        text,
                    };
                },
                onCancel: async () => {
                    await restoration.promise;
                    editing.value = false;
                },
            }),
        )!;
        editor.handleInput({currentTarget: {textContent: 'Draft'} as HTMLElement});
        editor.handleKeydown({
            key: 'Escape',
            ctrlKey: false,
            metaKey: false,
            preventDefault: vi.fn(),
        });
        const cancelled = expect(editor.commit()).rejects.toThrow('Restore failed');
        restoration.reject(new Error('Restore failed'));
        await cancelled;
        expect(editing.value).toBe(true);
        expect(editor.draftText.value).toBe('Draft');
        expect(entity.value.text).toBe('before');
        restoration = Promise.withResolvers<undefined>();
        editor.handleKeydown({
            key: 'Escape',
            ctrlKey: false,
            metaKey: false,
            preventDefault: vi.fn(),
        });
        const retrying = editor.commit();
        restoration.resolve(undefined);
        await retrying;
        expect(editing.value).toBe(false);
        expect(entity.value.text).toBe('before');
    });

    it.each(['Escape', 'Enter'])('leaves composing %s to the input method', async (key) => {
        const editing = ref(true);
        const commit = vi.fn();
        const cancel = vi.fn();
        const preventDefault = vi.fn();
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
        await Promise.resolve();
        editor.handleKeydown({
            key,
            isComposing: true,
            ctrlKey: true,
            metaKey: false,
            preventDefault,
        });
        expect(commit).not.toHaveBeenCalled();
        expect(cancel).not.toHaveBeenCalled();
        expect(preventDefault).not.toHaveBeenCalled();
        editor.handleBlur();
        expect(commit).toHaveBeenCalledOnce();
    });

    it('keeps editing open when moving into data-text-edit-menu or inspector and commits when focus leaves them', async () => {
        const {Window} = await import('happy-dom');
        const dom = new Window();
        const prevDoc = globalThis.document;
        const prevWin = globalThis.window;
        const prevHTMLElement = globalThis.HTMLElement;
        const prevNode = globalThis.Node;
        const prevFocusEvent = globalThis.FocusEvent;
        Object.assign(globalThis, {
            document: dom.document,
            window: dom.window,
            HTMLElement: dom.HTMLElement,
            Node: dom.Node,
            FocusEvent: dom.FocusEvent,
        });

        try {
            const editing = ref(false);
            const commit = vi.fn();
            const scope = effectScope();
            scopes.add(scope);
            const editor = scope.run(() =>
                useTextBoxInlineEdit({
                    entity: computed(() => entity.value),
                    editing,
                    onCommit: commit,
                    onCancel: vi.fn(),
                }),
            )!;

            const editorEl = dom.document.createElement('div');
            const menu = dom.document.createElement('div');
            menu.setAttribute('data-text-edit-menu', '');
            const menuButton = dom.document.createElement('button');
            menu.append(menuButton);
            const inspector = dom.document.createElement('div');
            inspector.setAttribute('data-annotation-inspector', '');
            const inspectorInput = dom.document.createElement('input');
            inspector.append(inspectorInput);
            const outside = dom.document.createElement('button');
            dom.document.body.append(editorEl, menu, inspector, outside);
            editor.editorRef.value = editorEl as unknown as HTMLElement;

            // Outside editing mode, focus leaving the menu does not commit
            menuButton.dispatchEvent(
                new dom.FocusEvent('focusout', {
                    bubbles: true,
                    relatedTarget: outside,
                }),
            );
            await Promise.resolve();
            expect(commit).not.toHaveBeenCalled();

            editing.value = true;
            await Promise.resolve();

            // Moving focus into the text-edit menu or inspector keeps the draft open
            editor.handleBlur({relatedTarget: menuButton as unknown as EventTarget});
            editor.handleBlur({relatedTarget: inspectorInput as unknown as EventTarget});
            expect(commit).not.toHaveBeenCalled();

            // Returning focus from menu back into editor or inspector keeps the draft open
            menuButton.dispatchEvent(
                new dom.FocusEvent('focusout', {
                    bubbles: true,
                    relatedTarget: editorEl,
                }),
            );
            menuButton.dispatchEvent(
                new dom.FocusEvent('focusout', {
                    bubbles: true,
                    relatedTarget: inspectorInput,
                }),
            );
            expect(commit).not.toHaveBeenCalled();

            // Leaving the text-edit menu to an unrelated control commits
            menuButton.dispatchEvent(
                new dom.FocusEvent('focusout', {
                    bubbles: true,
                    relatedTarget: outside,
                }),
            );
            await Promise.resolve();
            expect(commit).toHaveBeenCalledOnce();

            // After leaving editing mode, focusout events no longer trigger commits
            editing.value = false;
            await Promise.resolve();
            menuButton.dispatchEvent(
                new dom.FocusEvent('focusout', {
                    bubbles: true,
                    relatedTarget: outside,
                }),
            );
            await Promise.resolve();
            expect(commit).toHaveBeenCalledOnce();
        } finally {
            Object.assign(globalThis, {
                document: prevDoc,
                window: prevWin,
                HTMLElement: prevHTMLElement,
                Node: prevNode,
                FocusEvent: prevFocusEvent,
            });
            await dom.happyDOM.close();
        }
    });
});
