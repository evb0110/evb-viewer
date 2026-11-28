import {beforeEach, describe, expect, it, onTestFinished, afterEach, vi} from 'vitest';
import {ref} from 'vue';
import {createKeyboardEventFixture} from '@tests/unit/app/modules/workspace-shell/workspaceTestFixtures';
import {createPointerDownEvent} from '@tests/unit/app/modules/workspace-shell/composables/createPointerDownEvent';
import {
    createPageShortcutDeps as createDeps,
    getCapturedKeyDown,
    getCapturedOnEventFired,
    getCapturedPaste,
    getCapturedPointerDown,
    getPageShortcutsMocks,
    resetPageShortcutsTest,
    restorePageShortcutsTest,
    pressShortcut,
} from '@tests/helpers/usePageShortcutsTestFixtures';

const mocks = getPageShortcutsMocks();

async function mountShortcuts(
    deps: Parameters<(typeof import('@app/modules/workspace-shell/composables/usePageShortcuts'))['usePageShortcuts']>[0],
) {
    const {usePageShortcuts} = await import('@app/modules/workspace-shell/composables/usePageShortcuts');
    usePageShortcuts(deps);
}

describe('usePageShortcuts', () => {
    beforeEach(resetPageShortcutsTest);
    afterEach(restorePageShortcutsTest);

    it.each<{
        name: string;
        key: string;
        code?: string;
        command: 'handleZoomIn' | 'handleZoomOut' | 'handleActualSize' | 'handlePrint' | 'handleSave' | 'handleFitMode';
        renderer?: boolean;
        hasPdf?: boolean;
        enabled?: boolean;
        capture?: boolean;
        argument?: 'width' | 'height';
    }>([
        {name: 'web zoom in', key: '=', code: 'Equal', command: 'handleZoomIn'},
        {name: 'web print', key: 'p', command: 'handlePrint'},
        {name: 'printable non-PDF document', key: 'p', command: 'handlePrint', hasPdf: false},
        {name: 'disabled print', key: 'p', command: 'handlePrint', enabled: false},
        {name: 'web save', key: 's', command: 'handleSave'},
        {name: 'Electron save ownership', key: 's', command: 'handleSave', renderer: false},
        {name: 'delegated print ownership', key: 'p', command: 'handlePrint', renderer: false},
        {name: 'web fit width', key: '1', code: 'Digit1', command: 'handleFitMode', argument: 'width'},
        {name: 'Electron fit width ownership', key: '1', code: 'Digit1', command: 'handleFitMode', renderer: false},
        {name: 'capture save before editable control', key: 's', command: 'handleSave', capture: true},
        {name: 'capture print before editable control', key: 'p', command: 'handlePrint', capture: true},
        {name: 'Electron capture save ownership', key: 's', command: 'handleSave', renderer: false, capture: true},
        {name: 'disabled capture save', key: 's', command: 'handleSave', enabled: false, capture: true},
        {name: 'web zoom out', key: '-', code: 'Minus', command: 'handleZoomOut'},
        {name: 'web actual size', key: '0', code: 'Digit0', command: 'handleActualSize'},
        {name: 'web fit height', key: '2', code: 'Digit2', command: 'handleFitMode', argument: 'height'},
        {name: 'Electron fit height ownership', key: '2', code: 'Digit2', command: 'handleFitMode', renderer: false},
    ])(
        'routes $name',
        async ({
            key,
            code = `Key${key.toUpperCase()}`,
            command,
            renderer = true,
            hasPdf = true,
            enabled = true,
            capture = false,
            argument,
        }) => {
            mocks.shouldHandleRendererMenuAccelerators.mockReturnValue(renderer);
            const deps = createDeps();
            if (!hasPdf) {
                deps.pdfSrc.value = null;
            }
            deps.canPrint.value = enabled;
            deps.canSave.value = enabled;
            await mountShortcuts(deps);
            const stopPropagation = vi.fn();
            const preventDefault = pressShortcut(
                key,
                {
                    code,
                    metaKey: true,
                    stopPropagation,
                    target: capture ? {nodeName: 'TEXTAREA'} : null,
                },
                capture ? getCapturedKeyDown() : getCapturedOnEventFired(),
            );

            expect(preventDefault.mock.calls.length > 0).toBe(renderer);
            if (capture) {
                expect(stopPropagation).toHaveBeenCalledTimes(Number(renderer));
            }
            expect(deps[command]).toHaveBeenCalledTimes(Number(renderer && enabled));
            if (argument) {
                expect(deps[command]).toHaveBeenCalledWith(argument);
            }
        },
    );

    it('routes web Cmd/Ctrl+S to save while focus is inside editable annotation UI', async () => {
        mocks.shouldHandleRendererMenuAccelerators.mockReturnValue(true);
        const deps = createDeps();
        await mountShortcuts(deps);

        const fakeInput = {
            isContentEditable: false,
            closest: (selector: string) => (selector.includes('input') ? fakeInput : null),
        };
        vi.stubGlobal('HTMLElement', class HTMLElementStub {});
        Object.setPrototypeOf(fakeInput, HTMLElement.prototype);

        const preventDefault = pressShortcut('s', {code: 'KeyS', metaKey: true, target: fakeInput});

        expect(preventDefault).toHaveBeenCalled();
        expect(deps.handleSave).toHaveBeenCalledOnce();
    });

    it.each([
        {layout: 'Latin', key: 'b'},
        {layout: 'Cyrillic', key: 'и'},
    ])('toggles the sidebar for Ctrl+B in a $layout layout', async ({key}) => {
        const deps = createDeps();
        await mountShortcuts(deps);

        const preventDefault = pressShortcut(key, {code: 'KeyB', ctrlKey: true});
        expect(preventDefault).toHaveBeenCalledOnce();
        expect(deps.handleToggleSidebar).toHaveBeenCalledOnce();
    });

    it.each([
        {name: 'Shift+Cmd+B', key: 'B', code: 'KeyB', modifiers: {metaKey: true, shiftKey: true}},
        {name: 'Shift+Ctrl+B', key: 'B', code: 'KeyB', modifiers: {ctrlKey: true, shiftKey: true}},
        {name: 'Ctrl+Cmd+B', key: 'b', code: 'KeyB', modifiers: {ctrlKey: true, metaKey: true}},
        {name: 'Alt+Cmd+B', key: 'b', code: 'KeyB', modifiers: {metaKey: true, altKey: true}},
    ])('ignores $name instead of toggling the sidebar', async ({key, code, modifiers}) => {
        const deps = createDeps();
        await mountShortcuts(deps);

        const preventDefault = pressShortcut(key, {code, ...modifiers});
        expect(preventDefault).not.toHaveBeenCalled();
        expect(deps.handleToggleSidebar).not.toHaveBeenCalled();
    });

    it('ignores extra modifiers on web zoom, fit, and conflicting accelerator shortcuts', async () => {
        mocks.shouldHandleRendererMenuAccelerators.mockReturnValue(true);
        const deps = createDeps();
        await mountShortcuts(deps);

        for (const chord of [
            {key: ')', code: 'Digit0', metaKey: true, shiftKey: true},
            {key: '!', code: 'Digit1', metaKey: true, shiftKey: true},
            {key: '@', code: 'Digit2', metaKey: true, shiftKey: true},
            {key: '_', code: 'Minus', metaKey: true, shiftKey: true},
            {key: '+', code: 'NumpadAdd', metaKey: true, shiftKey: true},
            {key: '-', code: 'NumpadSubtract', metaKey: true, shiftKey: true},
            {key: '=', code: 'Equal', ctrlKey: true, metaKey: true},
            {key: 'P', code: 'KeyP', metaKey: true, shiftKey: true},
            {key: 'O', code: 'KeyO', metaKey: true, shiftKey: true},
            {key: 'S', code: 'KeyS', metaKey: true, shiftKey: true},
        ]) {
            const captureStop = vi.fn();
            const capturePrevent = pressShortcut(chord.key, {...chord, stopPropagation: captureStop}, getCapturedKeyDown());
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
        expect(pressShortcut('+', {code: 'Equal', metaKey: true, shiftKey: true})).toHaveBeenCalledOnce();
        expect(deps.handleZoomIn).toHaveBeenCalledOnce();

        // Capture leaves plain Cmd/Ctrl+O to the shell's open-file handler (which may reattach
        // behind this listener after KeepAlive navigation); bubble still suppresses browser Open.
        const openStop = vi.fn();
        expect(pressShortcut('o', {code: 'KeyO', metaKey: true, stopPropagation: openStop}, getCapturedKeyDown())).not.toHaveBeenCalled();
        expect(openStop).not.toHaveBeenCalled();
        expect(pressShortcut('o', {code: 'KeyO', metaKey: true})).toHaveBeenCalledOnce();
    });

    it('ignores modified Delete, Backspace, and Escape shortcuts', async () => {
        const deps = createDeps();
        deps.annotationTool.value = 'draw';
        await mountShortcuts(deps);

        for (const modifiers of [{shiftKey: true}, {altKey: true}, {ctrlKey: true}, {metaKey: true}]) {
            expect(pressShortcut('Delete', {code: 'Delete', ...modifiers})).not.toHaveBeenCalled();
            expect(pressShortcut('Backspace', {code: 'Backspace', ...modifiers})).not.toHaveBeenCalled();
            expect(pressShortcut('Escape', {code: 'Escape', ...modifiers})).not.toHaveBeenCalled();
        }
        expect(deps.pdfViewerRef.value?.deleteSelectedShape).not.toHaveBeenCalled();
        expect(deps.handleAnnotationToolChange).not.toHaveBeenCalled();
    });

    it.each([
        {layout: 'Cyrillic', key: 'а', code: 'KeyF', opens: true},
        {layout: 'Greek', key: 'φ', code: 'KeyF', opens: true},
        // AZERTY types F on the F key; Dvorak types U there.
        {layout: 'AZERTY', key: 'f', code: 'KeyF', opens: true},
        {layout: 'Dvorak', key: 'u', code: 'KeyF', opens: false},
        {layout: 'Dvorak', key: 'f', code: 'KeyY', opens: true},
        // An accented Latin letter (BÉPO's é) stays a letter of its own.
        {layout: 'BÉPO', key: 'é', code: 'KeyF', opens: false},
    ])('reads Ctrl+F from the $layout layout ($key on $code)', async ({key, code, opens}) => {
        const deps = createDeps();
        await mountShortcuts(deps);

        pressShortcut(key, {code, ctrlKey: true});
        expect(deps.openSearch).toHaveBeenCalledTimes(Number(opens));
    });

    it('skips shortcuts when editing text', async () => {
        const deps = createDeps();
        await mountShortcuts(deps);

        // Simulate an input element target using a minimal HTMLElement-like object
        const fakeInput = {
            isContentEditable: false,
            closest: (selector: string) => (selector.includes('input') ? fakeInput : null),
        };
        vi.stubGlobal('HTMLElement', class HTMLElementStub {});
        Object.setPrototypeOf(fakeInput, HTMLElement.prototype);

        const preventDefault = pressShortcut('b', {code: 'KeyB', metaKey: true, target: fakeInput});
        expect(preventDefault).not.toHaveBeenCalled();
    });

    it('opens search for Cmd/Ctrl+F even when focus starts in an editable field', async () => {
        const deps = createDeps();
        await mountShortcuts(deps);

        const fakeInput = {
            isContentEditable: false,
            closest: (selector: string) => (selector.includes('input') ? fakeInput : null),
        };
        vi.stubGlobal('HTMLElement', class HTMLElementStub {});
        Object.setPrototypeOf(fakeInput, HTMLElement.prototype);

        const preventDefault = pressShortcut('f', {code: 'KeyF', metaKey: true, target: fakeInput});

        expect(preventDefault).toHaveBeenCalledOnce();
        expect(deps.openSearch).toHaveBeenCalledOnce();
    });

    it('preserves an input method Escape before workspace cancellation', async () => {
        const deps = createDeps();
        deps.annotationTool.value = 'text';
        deps.annotationContextMenuVisible.value = true;
        await mountShortcuts(deps);
        const event = createKeyboardEventFixture({key: 'Escape'});
        Object.defineProperty(event, 'isComposing', {value: true});
        getCapturedOnEventFired()?.(event);
        expect(deps.closeAnnotationContextMenu).not.toHaveBeenCalled();
        expect(deps.handleAnnotationToolChange).not.toHaveBeenCalled();
    });

    it.each([false, true])('leaves editable Escape to the focused text editor with menus open %s', async (menusOpen) => {
        const deps = createDeps();
        deps.annotationTool.value = 'text';
        deps.annotationContextMenuVisible.value = menusOpen;
        deps.pageContextMenuVisible.value = menusOpen;
        const handleAnnotationEscape = vi.fn(() => true);
        const viewer = {
            ...deps.pdfViewerRef.value,
            handleAnnotationEscape,
        };
        const {usePageShortcuts} = await import('@app/modules/workspace-shell/composables/usePageShortcuts');
        usePageShortcuts({
            ...deps,
            pdfViewerRef: ref(viewer),
        });
        const fakeInput = {
            isContentEditable: true,
            closest: () => null,
        };
        vi.stubGlobal('HTMLElement', class HTMLElementStub {});
        onTestFinished(() => {
            vi.unstubAllGlobals();
        });
        Object.setPrototypeOf(fakeInput, HTMLElement.prototype);
        const preventDefault = pressShortcut('Escape', {target: fakeInput});
        expect(handleAnnotationEscape).not.toHaveBeenCalled();
        expect(deps.handleAnnotationToolChange).not.toHaveBeenCalled();
        expect(preventDefault).not.toHaveBeenCalled();
        expect(deps.closeAnnotationContextMenu).toHaveBeenCalledTimes(Number(menusOpen));
        expect(deps.closePageContextMenu).toHaveBeenCalledTimes(Number(menusOpen));
    });

    it('deactivates the annotation tool when Escape has no editor interaction to finish', async () => {
        const deps = createDeps();
        deps.annotationTool.value = 'draw';
        const {usePageShortcuts} = await import('@app/modules/workspace-shell/composables/usePageShortcuts');
        usePageShortcuts(deps);
        pressShortcut('Escape');
        expect(deps.handleAnnotationToolChange).toHaveBeenCalledWith('none');
    });

    it('finishes the current editor interaction before cancelling its tool on Escape', async () => {
        const deps = createDeps();
        deps.annotationTool.value = 'text';
        const handleAnnotationEscape = vi.fn(() => true);
        const {usePageShortcuts} = await import('@app/modules/workspace-shell/composables/usePageShortcuts');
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

    it('handles Escape to close context menus', async () => {
        const deps = createDeps();
        deps.annotationContextMenuVisible.value = true;
        deps.pageContextMenuVisible.value = true;
        await mountShortcuts(deps);

        pressShortcut('Escape');
        expect(deps.closeAnnotationContextMenu).toHaveBeenCalledOnce();
        expect(deps.closePageContextMenu).toHaveBeenCalledOnce();
    });

    it('deletes the selected shape on Delete without modifiers', async () => {
        const deps = createDeps();
        await mountShortcuts(deps);

        const preventDefault = pressShortcut('Delete', {code: 'Delete'});

        expect(preventDefault).toHaveBeenCalledOnce();
        expect(deps.pdfViewerRef.value?.deleteSelectedShape).toHaveBeenCalledOnce();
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
            const preventDefault = pressShortcut(key, {code: key, target: fakeInput});

            expect(preventDefault).not.toHaveBeenCalled();
        }
        expect(deps.pdfViewerRef.value?.deleteSelectedShape).not.toHaveBeenCalled();
    });

    it('leaves Delete, paging, Cmd+S and Cmd+B pressed inside a dialog to the dialog', async () => {
        mocks.shouldHandleRendererMenuAccelerators.mockReturnValue(true);
        const deps = createDeps();
        vi.stubGlobal('Element', class ElementStub {});
        const dialogButton = {closest: (selector: string) => (selector.includes('dialog') ? dialogButton : null)};
        Object.setPrototypeOf(dialogButton, Element.prototype);
        await mountShortcuts(deps);

        for (const key of ['Delete', 'PageDown']) {
            const preventDefault = pressShortcut(key, {code: key, target: dialogButton});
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
        pressShortcut('b', {code: 'KeyB', metaKey: true, target: dialogButton});
        expect(deps.handleToggleSidebar).not.toHaveBeenCalled();
        expect(deps.handleSave).not.toHaveBeenCalled();
        expect(deps.pdfViewerRef.value?.deleteSelectedShape).not.toHaveBeenCalled();
        vi.unstubAllGlobals();
    });

    it('ignores already-prevented, composing, and inactive-view keydown events', async () => {
        const deps = createDeps();
        await mountShortcuts(deps);

        const prevented = createKeyboardEventFixture({key: 'f', code: 'KeyF', ctrlKey: true});
        Object.defineProperty(prevented, 'defaultPrevented', {value: true});
        getCapturedOnEventFired()?.(prevented);
        expect(deps.openSearch).not.toHaveBeenCalled();

        const composing = createKeyboardEventFixture({key: 'PageDown', code: 'PageDown'});
        Object.defineProperty(composing, 'isComposing', {value: true});
        getCapturedOnEventFired()?.(composing);
        expect(deps.handleGoToPage).not.toHaveBeenCalled();

        mocks.shouldHandleRendererMenuAccelerators.mockReturnValue(true);
        const composingSavePreventDefault = vi.fn();
        const composingSaveStopPropagation = vi.fn();
        const composingSave = createKeyboardEventFixture({
            key: 's',
            code: 'KeyS',
            ctrlKey: true,
            preventDefault: composingSavePreventDefault,
            stopPropagation: composingSaveStopPropagation,
            target: {nodeName: 'TEXTAREA'},
        });
        Object.defineProperty(composingSave, 'isComposing', {value: true});
        getCapturedKeyDown()?.(composingSave);
        getCapturedOnEventFired()?.(composingSave);
        expect(composingSavePreventDefault).not.toHaveBeenCalled();
        expect(composingSaveStopPropagation).not.toHaveBeenCalled();
        expect(deps.handleSave).not.toHaveBeenCalled();

        deps.isActive.value = false;
        expect(pressShortcut('f', {code: 'KeyF', ctrlKey: true})).not.toHaveBeenCalled();
        expect(deps.openSearch).not.toHaveBeenCalled();
    });

    it('ignores modified Alt shortcuts', async () => {
        const deps = createDeps();
        await mountShortcuts(deps);

        const preventDefault = pressShortcut('b', {code: 'KeyB', metaKey: true, altKey: true});

        expect(preventDefault).not.toHaveBeenCalled();
        expect(deps.handleToggleSidebar).not.toHaveBeenCalled();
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

    it.each([
        ['i', 'handleInsertImageFromFile'],
        ['v', 'handlePasteImageFromClipboard'],
    ] as const)('routes web Shift+Cmd/Ctrl+%s to the Edit menu image command', async (key, command) => {
        mocks.shouldHandleRendererMenuAccelerators.mockReturnValue(true);
        const deps = createDeps();
        await mountShortcuts(deps);

        const preventDefault = pressShortcut(key.toUpperCase(), {ctrlKey: true, shiftKey: true});

        expect(preventDefault).toHaveBeenCalledOnce();
        expect(deps[command]).toHaveBeenCalledOnce();
    });

    it('leaves Shift+Cmd/Ctrl+V to the Electron menu and to editable fields', async () => {
        const deps = createDeps();
        await mountShortcuts(deps);
        const pastePlainText = {
            key: 'V',
            ctrlKey: true,
            shiftKey: true,
        } as const;

        getCapturedOnEventFired()?.(createKeyboardEventFixture(pastePlainText));
        mocks.shouldHandleRendererMenuAccelerators.mockReturnValue(true);
        const fakeInput = {
            isContentEditable: false,
            closest: (selector: string) => (selector.includes('input') ? fakeInput : null),
        };
        vi.stubGlobal('HTMLElement', class HTMLElementStub {});
        Object.setPrototypeOf(fakeInput, HTMLElement.prototype);
        pressShortcut('V', {...pastePlainText, target: fakeInput});

        expect(deps.handlePasteImageFromClipboard).not.toHaveBeenCalled();
    });

    it('places the image a paste event carries, except into an editable field', async () => {
        const deps = createDeps();
        await mountShortcuts(deps);
        const image = new File([Uint8Array.of(1)], 'image.png', {type: 'image/png'});
        const paste = (target: unknown, files: File[]) => {
            const event = new Event('paste', {cancelable: true});
            Object.defineProperties(event, {
                target: {value: target},
                clipboardData: {value: {files}},
            });
            getCapturedPaste()?.(event as ClipboardEvent);
            return event.defaultPrevented;
        };

        expect(paste(null, [new File(['text'], 'note.txt', {type: 'text/plain'})])).toBe(false);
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

    it('closes visible shortcut menus on outside pointerdown', async () => {
        const deps = createDeps();
        deps.annotationContextMenuVisible.value = true;
        deps.pageContextMenuVisible.value = true;
        await mountShortcuts(deps);

        const target = {closest: vi.fn(() => null)};
        vi.stubGlobal('HTMLElement', class HTMLElementStub {});
        Object.setPrototypeOf(target, HTMLElement.prototype);

        getCapturedPointerDown()?.(createPointerDownEvent(target));

        expect(deps.closeAnnotationContextMenu).toHaveBeenCalledOnce();
        expect(deps.closePageContextMenu).toHaveBeenCalledOnce();
    });
});
