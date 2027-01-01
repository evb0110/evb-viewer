import { caretFromPoint } from '@app/utils/caretFromPoint';
import type { IAnnotationTextEditPoint } from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import { useEventListener } from '@vueuse/core';
import type { ComputedRef, Ref } from 'vue';
import { normalizeAnnotationText, type ITextBoxEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { hasCommandShortcutModifiers, hasNoShortcutModifiers } from '@app/utils/shortcutKey';

interface ITextBoxInlineEditOptions {
    entity: ComputedRef<ITextBoxEntity>;
    editing: Readonly<Ref<boolean>>;
    recoveredDraftText?: Readonly<Ref<string | null>>;
    caretPoint?: Readonly<Ref<IAnnotationTextEditPoint | null>>;
    onCommit: (text: string, options?: { restoreFocus: boolean }) => void | Promise<void>;
    onCancel: () => void | Promise<void>;
}

interface ITextBoxInputEvent {
    currentTarget: EventTarget | null;
    target?: EventTarget | null;
    isComposing?: boolean;
}

interface ITextBoxKeydownEvent {
    key: string;
    isComposing?: boolean;
    altKey?: boolean;
    ctrlKey: boolean;
    metaKey: boolean;
    shiftKey?: boolean;
    preventDefault: () => void;
}

export interface ITextBoxInlineEdit {
    readonly editorRef: Ref<HTMLElement | null>;
    readonly draftText: Ref<string>;
    readonly pendingCompletion: Promise<void> | null;
    commit(): void | Promise<void>;
    handleInput(event: ITextBoxInputEvent): void;
    handleKeydown(event: ITextBoxKeydownEvent): void;
    handleBlur(event?: Pick<FocusEvent, 'relatedTarget'>): void;
}

interface IEditorTextTarget {
    readonly innerText?: unknown;
    readonly textContent: string | null;
}

function readEditorText(element: IEditorTextTarget) {
    const innerText = element.innerText;
    return normalizeAnnotationText(typeof innerText === 'string' ? innerText : (element.textContent ?? ''));
}

function placeEditorCaret(element: HTMLElement, point: IAnnotationTextEditPoint | null) {
    if (typeof document === 'undefined' || typeof window === 'undefined') {
        return;
    }
    element.focus();
    const selection = window.getSelection();
    if (!selection) {
        return;
    }
    const position = point ? caretFromPoint(point.clientX, point.clientY) : null;
    const range = document.createRange();
    if (position && element.contains(position.node)) {
        range.setStart(position.node, position.offset);
        range.collapse(true);
    } else {
        range.selectNodeContents(element);
        range.collapse(false);
    }
    selection.removeAllRanges();
    selection.addRange(range);
}

function isEditorElement(value: EventTarget | null): value is EventTarget & IEditorTextTarget {
    if (typeof HTMLElement !== 'undefined') {
        return value instanceof HTMLElement;
    }
    return (
        typeof value === 'object' &&
        value !== null &&
        'textContent' in value &&
        (value.textContent === null || typeof value.textContent === 'string')
    );
}

export const useTextBoxInlineEdit = (options: ITextBoxInlineEditOptions): ITextBoxInlineEdit => {
    const editorRef = shallowRef<HTMLElement | null>(null);
    const draftText = ref(options.entity.value.text);
    let completion: Promise<void> | null = null;

    async function focusEditor() {
        await nextTick();
        if (options.editing.value && editorRef.value) {
            editorRef.value.textContent = draftText.value;
            placeEditorCaret(editorRef.value, options.caretPoint?.value ?? null);
        }
    }

    useEventListener(() => (options.editing.value && typeof document !== 'undefined' ? document : null), 'focusout', handleContextFocusOut);

    watch(
        options.editing,
        (editing) => {
            if (!editing) {
                return;
            }
            completion = null;
            draftText.value = options.recoveredDraftText?.value ?? options.entity.value.text;
            void focusEditor();
        },
        { immediate: true },
    );

    function handleInput(event: ITextBoxInputEvent) {
        if (!options.editing.value || event.isComposing) {
            return;
        }
        const target = event.currentTarget ?? event.target ?? null;
        if (!isEditorElement(target)) {
            return;
        }
        draftText.value = readEditorText(target);
    }

    function complete(action: () => void | Promise<void>) {
        if (!options.editing.value) {
            return;
        }
        if (completion) {
            return completion;
        }
        const pending = (async () => {
            if (typeof document !== 'undefined' && document.fonts) {
                await document.fonts.ready;
            }
            await action();
        })();
        completion = pending;
        void pending.catch(() => {
            if (completion === pending) {
                completion = null;
                if (editorRef.value?.ownerDocument.activeElement !== editorRef.value) {
                    void focusEditor();
                }
            }
        });
        return pending;
    }

    const commit = (restoreFocus = false) => complete(() => options.onCommit(draftText.value, { restoreFocus }));

    function handleKeydown(event: ITextBoxKeydownEvent) {
        if (event.isComposing || !options.editing.value) {
            return;
        }
        if (event.key === 'Escape' && hasNoShortcutModifiers(event)) {
            event.preventDefault();
            void complete(options.onCancel);
            return;
        }
        if (event.key === 'Enter' && hasCommandShortcutModifiers(event)) {
            event.preventDefault();
            void commit(true);
        }
    }

    // The inspector and the app menu's text editing act on this draft, so
    // moving to either keeps it open.
    function isEditingContextTarget(target: EventTarget | null | undefined) {
        return (
            typeof HTMLElement !== 'undefined' &&
            target instanceof HTMLElement &&
            Boolean(target.closest('[data-annotation-inspector], [data-text-edit-menu]'))
        );
    }

    function handleContextFocusOut(event: FocusEvent) {
        const target = event.relatedTarget;
        if (
            options.editing.value &&
            isEditingContextTarget(event.target) &&
            !isEditingContextTarget(target) &&
            !(typeof Node !== 'undefined' && target instanceof Node && editorRef.value?.contains(target))
        ) {
            void commit();
        }
    }

    function handleBlur(event?: Pick<FocusEvent, 'relatedTarget'>) {
        if (!isEditingContextTarget(event?.relatedTarget)) {
            void commit();
        }
    }

    return {
        editorRef,
        draftText,
        get pendingCompletion() {
            return options.editing.value ? completion : null;
        },
        commit,
        handleInput,
        handleKeydown,
        handleBlur,
    };
};
