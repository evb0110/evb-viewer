import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import { createKeyboardEventFixture } from '@tests/unit/app/modules/workspace-shell/workspaceTestFixtures';
import {
    createPageShortcutDeps as createDeps,
    getCapturedKeyDown,
    getCapturedOnEventFired,
    getCapturedPaste,
    resetPageShortcutsTest,
    restorePageShortcutsTest,
    pressShortcut,
} from '@tests/helpers/usePageShortcutsTestFixtures';

async function mountShortcuts(
    deps: Parameters<(typeof import('@app/modules/workspace-shell/composables/usePageShortcuts'))['usePageShortcuts']>[0],
) {
    const { usePageShortcuts } = await import('@app/modules/workspace-shell/composables/usePageShortcuts');
    usePageShortcuts(deps);
}

describe('usePageShortcuts', () => {
    beforeEach(resetPageShortcutsTest);
    afterEach(restorePageShortcutsTest);

    it.each<{
        name: string;
        key: string;
        code?: string;
        command: 'handlePrint' | 'handleSave' | 'handleFitMode';
        capture?: boolean;
        argument?: 'width' | 'height';
    }>([
        { name: 'web print', key: 'p', command: 'handlePrint' },
        { name: 'web fit width', key: '1', code: 'Digit1', command: 'handleFitMode', argument: 'width' },
        { name: 'capture save before editable control', key: 's', command: 'handleSave', capture: true },
    ])('routes $name', async ({ key, code = `Key${key.toUpperCase()}`, command, capture = false, argument }) => {
        const deps = createDeps();
        await mountShortcuts(deps);
        const stopPropagation = vi.fn();
        const preventDefault = pressShortcut(
            key,
            {
                code,
                metaKey: true,
                stopPropagation,
                target: capture ? { nodeName: 'TEXTAREA' } : null,
            },
            capture ? getCapturedKeyDown() : getCapturedOnEventFired(),
        );

        expect(preventDefault).toHaveBeenCalled();
        if (capture) {
            expect(stopPropagation).toHaveBeenCalledOnce();
        }
        expect(deps[command]).toHaveBeenCalledOnce();
        if (argument) {
            expect(deps[command]).toHaveBeenCalledWith(argument);
        }
    });

    it('routes web Cmd/Ctrl+S to save while focus is inside editable annotation UI', async () => {
        const deps = createDeps();
        await mountShortcuts(deps);

        const fakeInput = {
            isContentEditable: false,
            closest: (selector: string) => (selector.includes('input') ? fakeInput : null),
        };
        vi.stubGlobal('HTMLElement', class HTMLElementStub {});
        Object.setPrototypeOf(fakeInput, HTMLElement.prototype);

        const preventDefault = pressShortcut('s', { code: 'KeyS', metaKey: true, target: fakeInput });

        expect(preventDefault).toHaveBeenCalled();
        expect(deps.handleSave).toHaveBeenCalledOnce();
    });

    it('ignores extra modifiers on web zoom, fit, and conflicting accelerator shortcuts', async () => {
        const deps = createDeps();
        await mountShortcuts(deps);

        for (const chord of [
            { key: ')', code: 'Digit0', metaKey: true, shiftKey: true },
            { key: '!', code: 'Digit1', metaKey: true, shiftKey: true },
            { key: '@', code: 'Digit2', metaKey: true, shiftKey: true },
            { key: '_', code: 'Minus', metaKey: true, shiftKey: true },
            { key: '+', code: 'NumpadAdd', metaKey: true, shiftKey: true },
            { key: '-', code: 'NumpadSubtract', metaKey: true, shiftKey: true },
            { key: '=', code: 'Equal', ctrlKey: true, metaKey: true },
            { key: 'P', code: 'KeyP', metaKey: true, shiftKey: true },
            { key: 'O', code: 'KeyO', metaKey: true, shiftKey: true },
            { key: 'S', code: 'KeyS', metaKey: true, shiftKey: true },
        ]) {
            const captureStop = vi.fn();
            const capturePrevent = pressShortcut(chord.key, { ...chord, stopPropagation: captureStop }, getCapturedKeyDown());
            expect(capturePrevent, `capture ${chord.code}`).not.toHaveBeenCalled();
            expect(captureStop, `capture stop ${chord.code}`).not.toHaveBeenCalled();

            const bubblePrevent = pressShortcut(chord.key, chord);
            expect(bubblePrevent, `bubble ${chord.code}`).not.toHaveBeenCalled();
        }

        expect(deps.handleActualSize).not.toHaveBeenCalled();
        expect(deps.handleFitMode).not.toHaveBeenCalled();
        expect(deps.handleZoomIn).not.toHaveBeenCalled();
        expect(deps.handleZoomOut).not.toHaveBeenCalled();
        expect(deps.handlePrint).not.toHaveBeenCalled();
        expect(deps.handleSave).not.toHaveBeenCalled();

        // US/ANSI Cmd+Shift+= ('+' on Equal) still triggers Zoom In.
        expect(pressShortcut('+', { code: 'Equal', metaKey: true, shiftKey: true })).toHaveBeenCalledOnce();
        expect(deps.handleZoomIn).toHaveBeenCalledOnce();

        // Capture leaves plain Cmd/Ctrl+O to the shell's open-file handler (which may reattach
        // behind this listener after KeepAlive navigation); bubble still suppresses browser Open.
        const openStop = vi.fn();
        expect(pressShortcut('o', { code: 'KeyO', metaKey: true, stopPropagation: openStop }, getCapturedKeyDown())).not.toHaveBeenCalled();
        expect(openStop).not.toHaveBeenCalled();
        expect(pressShortcut('o', { code: 'KeyO', metaKey: true })).toHaveBeenCalledOnce();
    });

    it('ignores modified Delete, Backspace, and Escape shortcuts', async () => {
        const deps = createDeps();
        deps.annotationTool.value = 'draw';
        await mountShortcuts(deps);

        for (const modifiers of [{ shiftKey: true }, { altKey: true }, { ctrlKey: true }, { metaKey: true }]) {
            expect(pressShortcut('Delete', { code: 'Delete', ...modifiers })).not.toHaveBeenCalled();
            expect(pressShortcut('Backspace', { code: 'Backspace', ...modifiers })).not.toHaveBeenCalled();
            expect(pressShortcut('Escape', { code: 'Escape', ...modifiers })).not.toHaveBeenCalled();
        }
        expect(deps.pdfViewerRef.value?.deleteSelectedShape).not.toHaveBeenCalled();
        expect(deps.handleAnnotationToolChange).not.toHaveBeenCalled();
    });

    it.each([
        { layout: 'Cyrillic', key: 'а', code: 'KeyF', opens: true },
        // Dvorak types U on the F key, so Ctrl+F there is a letter of its own.
        { layout: 'Dvorak', key: 'u', code: 'KeyF', opens: false },
    ])('reads Ctrl+F from the $layout layout ($key on $code)', async ({ key, code, opens }) => {
        const deps = createDeps();
        await mountShortcuts(deps);

        pressShortcut(key, { code, ctrlKey: true });
        expect(deps.openSearch).toHaveBeenCalledTimes(Number(opens));
    });

    it('preserves an input method Escape before workspace cancellation', async () => {
        const deps = createDeps();
        deps.annotationTool.value = 'text';
        deps.annotationContextMenuVisible.value = true;
        await mountShortcuts(deps);
        const event = createKeyboardEventFixture({ key: 'Escape' });
        Object.defineProperty(event, 'isComposing', { value: true });
        getCapturedOnEventFired()?.(event);
        expect(deps.closeAnnotationContextMenu).not.toHaveBeenCalled();
        expect(deps.handleAnnotationToolChange).not.toHaveBeenCalled();
    });

    it('finishes the current editor interaction before cancelling its tool on Escape', async () => {
        const deps = createDeps();
        deps.annotationTool.value = 'text';
        const handleAnnotationEscape = vi.fn(() => true);
        const { usePageShortcuts } = await import('@app/modules/workspace-shell/composables/usePageShortcuts');
        usePageShortcuts({
            ...deps,
            pdfViewerRef: ref({
                ...deps.pdfViewerRef.value,
                handleAnnotationEscape,
            }),
        });
        pressShortcut('Escape');
        expect(handleAnnotationEscape).toHaveBeenCalledOnce();
        expect(deps.handleAnnotationToolChange).not.toHaveBeenCalled();
    });

    it('does not intercept Delete or Backspace inside editable fields', async () => {
        const deps = createDeps();
        const fakeInput = {
            isContentEditable: false,
            closest: (selector: string) => (selector.includes('input') ? fakeInput : null),
        };
        vi.stubGlobal('HTMLElement', class HTMLElementStub {});
        Object.setPrototypeOf(fakeInput, HTMLElement.prototype);
        await mountShortcuts(deps);

        for (const key of ['Delete', 'Backspace']) {
            const preventDefault = pressShortcut(key, { code: key, target: fakeInput });

            expect(preventDefault).not.toHaveBeenCalled();
        }
        expect(deps.pdfViewerRef.value?.deleteSelectedShape).not.toHaveBeenCalled();
    });

    it('leaves Delete, paging, Cmd+S and Cmd+B pressed inside a dialog to the dialog', async () => {
        const deps = createDeps();
        vi.stubGlobal('Element', class ElementStub {});
        const dialogButton = { closest: (selector: string) => (selector.includes('dialog') ? dialogButton : null) };
        Object.setPrototypeOf(dialogButton, Element.prototype);
        await mountShortcuts(deps);

        for (const key of ['Delete', 'PageDown']) {
            const preventDefault = pressShortcut(key, { code: key, target: dialogButton });
            expect(preventDefault, key).not.toHaveBeenCalled();
        }
        const save = createKeyboardEventFixture({
            key: 's',
            code: 'KeyS',
            metaKey: true,
            ctrlKey: false,
            altKey: false,
            target: dialogButton,
        });
        getCapturedKeyDown()?.(save);
        pressShortcut('b', { code: 'KeyB', metaKey: true, target: dialogButton });
        expect(deps.handleToggleSidebar).not.toHaveBeenCalled();
        expect(deps.handleSave).not.toHaveBeenCalled();
        expect(deps.pdfViewerRef.value?.deleteSelectedShape).not.toHaveBeenCalled();
        vi.unstubAllGlobals();
    });

    it('ignores already-prevented, composing, and inactive-view keydown events', async () => {
        const deps = createDeps();
        await mountShortcuts(deps);

        const prevented = createKeyboardEventFixture({ key: 'f', code: 'KeyF', ctrlKey: true });
        Object.defineProperty(prevented, 'defaultPrevented', { value: true });
        getCapturedOnEventFired()?.(prevented);
        expect(deps.openSearch).not.toHaveBeenCalled();

        const composing = createKeyboardEventFixture({ key: 'PageDown', code: 'PageDown' });
        Object.defineProperty(composing, 'isComposing', { value: true });
        getCapturedOnEventFired()?.(composing);
        expect(deps.handleGoToPage).not.toHaveBeenCalled();

        const composingSavePreventDefault = vi.fn();
        const composingSaveStopPropagation = vi.fn();
        const composingSave = createKeyboardEventFixture({
            key: 's',
            code: 'KeyS',
            ctrlKey: true,
            preventDefault: composingSavePreventDefault,
            stopPropagation: composingSaveStopPropagation,
            target: { nodeName: 'TEXTAREA' },
        });
        Object.defineProperty(composingSave, 'isComposing', { value: true });
        getCapturedKeyDown()?.(composingSave);
        getCapturedOnEventFired()?.(composingSave);
        expect(composingSavePreventDefault).not.toHaveBeenCalled();
        expect(composingSaveStopPropagation).not.toHaveBeenCalled();
        expect(deps.handleSave).not.toHaveBeenCalled();

        deps.isActive.value = false;
        expect(pressShortcut('f', { code: 'KeyF', ctrlKey: true })).not.toHaveBeenCalled();
        expect(deps.openSearch).not.toHaveBeenCalled();
    });

    it('honors the host non-interactive state while a document source remains', async () => {
        // Keep pdfSrc populated on purpose. The host flag is authoritative and
        // may turn false during a transition before the source is cleared.
        const deps = {
            ...createDeps(),
            hasInteractiveDocument: ref(false),
        };
        await mountShortcuts(deps);

        expect(pressShortcut('PageDown')).not.toHaveBeenCalled();
        expect(deps.handleGoToPage).not.toHaveBeenCalled();
    });

    it('leaves Shift+Cmd/Ctrl+V to editable fields', async () => {
        const deps = createDeps();
        await mountShortcuts(deps);
        const pastePlainText = {
            key: 'V',
            ctrlKey: true,
            shiftKey: true,
        } as const;

        const fakeInput = {
            isContentEditable: false,
            closest: (selector: string) => (selector.includes('input') ? fakeInput : null),
        };
        vi.stubGlobal('HTMLElement', class HTMLElementStub {});
        Object.setPrototypeOf(fakeInput, HTMLElement.prototype);
        pressShortcut('V', { ...pastePlainText, target: fakeInput });

        expect(deps.handlePasteImageFromClipboard).not.toHaveBeenCalled();
    });

    it('places the image a paste event carries, except into an editable field', async () => {
        const deps = createDeps();
        await mountShortcuts(deps);
        const image = new File([Uint8Array.of(1)], 'image.png', { type: 'image/png' });
        const paste = (target: unknown, files: File[]) => {
            const event = new Event('paste', { cancelable: true });
            Object.defineProperties(event, {
                target: { value: target },
                clipboardData: { value: { files } },
            });
            getCapturedPaste()?.(event as ClipboardEvent);
            return event.defaultPrevented;
        };

        expect(paste(null, [new File(['text'], 'note.txt', { type: 'text/plain' })])).toBe(false);
        expect(deps.handlePasteImageFile).not.toHaveBeenCalled();
        const fakeEditor = {
            isContentEditable: true,
            closest: () => fakeEditor,
        };
        vi.stubGlobal('HTMLElement', class HTMLElementStub {});
        Object.setPrototypeOf(fakeEditor, HTMLElement.prototype);
        expect(paste(fakeEditor, [image])).toBe(false);
        expect(deps.handlePasteImageFile).not.toHaveBeenCalled();

        expect(paste(null, [image])).toBe(true);
        expect(deps.handlePasteImageFile).toHaveBeenCalledWith(image);
    });

    it('yields Zen Escape and treats shortcuts as in-dialog when a modal or dialog is open', async () => {
        const { isInDialog, shouldExitZenModeOnEscape } = await import('@app/modules/workspace-shell/composables/usePageShortcuts');
        const escapeEvent = createKeyboardEventFixture({ key: 'Escape', code: 'Escape' });

        expect(shouldExitZenModeOnEscape(escapeEvent, { isFullscreen: true, hasOpenModal: false })).toBe(true);
        expect(shouldExitZenModeOnEscape(escapeEvent, { isFullscreen: true, hasOpenModal: true })).toBe(false);
        expect(shouldExitZenModeOnEscape(escapeEvent, { isFullscreen: false, hasOpenModal: false })).toBe(false);

        const fakeDialog = {
            closest: (selector: string) => (selector.includes('[role="dialog"]') ? fakeDialog : null),
        };
        vi.stubGlobal('Element', class ElementStub {});
        Object.setPrototypeOf(fakeDialog, Element.prototype);
        const dialogEscape = createKeyboardEventFixture({ key: 'Escape', code: 'Escape', target: fakeDialog as unknown as EventTarget });
        expect(shouldExitZenModeOnEscape(dialogEscape, { isFullscreen: true, hasOpenModal: false })).toBe(false);

        const modalDoc = { documentElement: { hasAttribute: (name: string) => name === 'data-modal-open' } };
        vi.stubGlobal('document', modalDoc);
        expect(isInDialog(null)).toBe(true);
        expect(shouldExitZenModeOnEscape(escapeEvent, { isFullscreen: true, hasOpenModal: false })).toBe(false);
    });
});
