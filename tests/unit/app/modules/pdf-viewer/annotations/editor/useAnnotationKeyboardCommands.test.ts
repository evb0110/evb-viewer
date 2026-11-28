// @vitest-environment happy-dom
import {describe, expect, it, vi} from 'vitest';
import {shallowRef} from 'vue';
import {useAnnotationKeyboardCommands} from '@app/modules/pdf-viewer/annotations/editor/useAnnotationKeyboardCommands';
import {asAnnotationId} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';

function harness() {
    return {
        selectedIds: shallowRef(new Set([asAnnotationId('one')])),
        deleteSelection: vi.fn(),
        nudgeSelection: vi.fn(),
        nudgeSelectionByPdfPoints: vi.fn(),
        undo: vi.fn(() => true),
        redo: vi.fn(() => true),
        selectAll: vi.fn(() => true),
        handleEscape: vi.fn(() => true),
    };
}

describe('useAnnotationKeyboardCommands', () => {
    it('handles deletion, point nudges, and atomic undo and redo routing', () => {
        const surface = harness();
        const commands = useAnnotationKeyboardCommands({
            surface,
            pageView: () => [0, 0, 612, 792],
        });
        const key = (value: string, init: Partial<KeyboardEvent> = {}) => {
            let prevented = false;
            const event = {
                key: value,
                altKey: false,
                ctrlKey: false,
                metaKey: false,
                shiftKey: false,
                target: null,
                preventDefault: () => {
                    prevented = true;
                },
                stopPropagation: vi.fn(),
                ...init,
                get defaultPrevented() {
                    return prevented;
                },
            } as KeyboardEvent;
            commands.handleKeydown(event);
            return event;
        };

        expect(key('Delete').defaultPrevented).toBe(true);
        expect(key('ArrowRight').defaultPrevented).toBe(true);
        expect(key('ArrowRight', {shiftKey: true}).defaultPrevented).toBe(true);
        expect(key('z', {ctrlKey: true}).defaultPrevented).toBe(true);
        expect(
            key('z', {
                metaKey: true,
                shiftKey: true,
            }).defaultPrevented,
        ).toBe(true);
        expect(surface.deleteSelection).toHaveBeenCalledTimes(1);
        expect(surface.nudgeSelectionByPdfPoints).toHaveBeenNthCalledWith(1, 1, 0, [0, 0, 612, 792], 0);
        expect(surface.nudgeSelectionByPdfPoints).toHaveBeenNthCalledWith(2, 10, 0, [0, 0, 612, 792], 0);
        expect(surface.undo).toHaveBeenCalledOnce();
        expect(surface.redo).toHaveBeenCalledOnce();
    });

    it('leaves modified shortcuts alone', () => {
        const surface = harness();
        const commands = useAnnotationKeyboardCommands({surface});
        const event = {
            key: 'Delete',
            target: null,
            altKey: false,
            ctrlKey: true,
            metaKey: false,
            shiftKey: false,
            preventDefault: vi.fn(),
            stopPropagation: vi.fn(),
        };
        expect(commands.handleKeydown(event)).toBe(false);
        expect(surface.deleteSelection).not.toHaveBeenCalled();
    });

    it('allows undo with no selection', () => {
        const surface = harness();
        surface.selectedIds.value = new Set();
        const commands = useAnnotationKeyboardCommands({surface});
        const event = {
            key: 'z',
            target: null,
            altKey: false,
            ctrlKey: true,
            metaKey: false,
            shiftKey: false,
            preventDefault: vi.fn(),
            stopPropagation: vi.fn(),
        };
        expect(commands.handleKeydown(event)).toBe(true);
        expect(surface.undo).toHaveBeenCalledOnce();
    });

    it('does not nudge when page geometry is unavailable', () => {
        const surface = harness();
        const commands = useAnnotationKeyboardCommands({surface});
        const event = {
            key: 'ArrowRight',
            target: null,
            altKey: false,
            ctrlKey: false,
            metaKey: false,
            shiftKey: false,
            preventDefault: vi.fn(),
            stopPropagation: vi.fn(),
        };

        expect(commands.handleKeydown(event)).toBe(false);
        expect(surface.nudgeSelection).not.toHaveBeenCalled();
        expect(surface.nudgeSelectionByPdfPoints).not.toHaveBeenCalled();
        expect(event.preventDefault).not.toHaveBeenCalled();
    });
    it.each(['input', 'textarea', 'select', 'contenteditable'])('leaves native Select All in %s', (kind) => {
        const surface = harness();
        const commands = useAnnotationKeyboardCommands({surface});
        const host = document.createElement(kind === 'contenteditable' ? 'div' : kind);
        if (kind === 'contenteditable') {
            host.contentEditable = 'true';
        }
        const target = kind === 'contenteditable' ? host.appendChild(document.createElement('span')) : host;
        const event = new KeyboardEvent('keydown', {
            key: 'a',
            metaKey: true,
            cancelable: true,
        });
        Object.defineProperty(event, 'target', {value: target});
        expect(commands.handleKeydown(event)).toBe(false);
        expect(event.defaultPrevented).toBe(false);
        expect(surface.selectAll).not.toHaveBeenCalled();
    });

    it('routes Select All from the focused annotation layer and ignores composing keys', () => {
        const surface = harness();
        const commands = useAnnotationKeyboardCommands({surface});
        const event = new KeyboardEvent('keydown', {
            key: 'a',
            metaKey: true,
            cancelable: true,
        });
        Object.defineProperty(event, 'target', {value: document.createElement('div')});
        expect(commands.handleKeydown(event)).toBe(true);
        expect(event.defaultPrevented).toBe(true);
        expect(surface.selectAll).toHaveBeenCalledOnce();
        const composing = new KeyboardEvent('keydown', {
            key: 'Escape',
            isComposing: true,
            cancelable: true,
        });
        expect(commands.handleKeydown(composing)).toBe(false);
        expect(surface.handleEscape).not.toHaveBeenCalled();
    });

    it('rejects extra modifiers on Select All, Redo, Delete, Escape, and Enter', () => {
        const surface = harness();
        const placeTextBox = vi.fn(() => true);
        const commands = useAnnotationKeyboardCommands({
            surface,
            placeTextBox,
        });
        const makeEvent = (overrides: Partial<KeyboardEvent>) => ({
            key: 'a',
            altKey: false,
            ctrlKey: false,
            metaKey: false,
            shiftKey: false,
            target: null,
            preventDefault: vi.fn(),
            stopPropagation: vi.fn(),
            ...overrides,
        });

        for (const event of [
            makeEvent({key: 'A', metaKey: true, shiftKey: true}),
            makeEvent({key: 'A', ctrlKey: true, shiftKey: true}),
            makeEvent({key: 'a', ctrlKey: true, metaKey: true}),
            makeEvent({key: 'Y', ctrlKey: true, shiftKey: true}),
            makeEvent({key: 'y', metaKey: true}),
            makeEvent({key: 'z', ctrlKey: true, metaKey: true}),
            makeEvent({key: 'Delete', shiftKey: true}),
            makeEvent({key: 'Backspace', shiftKey: true}),
            makeEvent({key: 'Escape', shiftKey: true}),
            makeEvent({key: 'Escape', metaKey: true}),
            makeEvent({key: 'Enter', shiftKey: true}),
            makeEvent({key: 'Enter', metaKey: true}),
            makeEvent({key: 'a', metaKey: true, defaultPrevented: true}),
        ]) {
            expect(commands.handleKeydown(event), JSON.stringify(event)).toBe(false);
            expect(event.preventDefault).not.toHaveBeenCalled();
        }
        expect(surface.selectAll).not.toHaveBeenCalled();
        expect(surface.redo).not.toHaveBeenCalled();
        expect(surface.undo).not.toHaveBeenCalled();
        expect(surface.deleteSelection).not.toHaveBeenCalled();
        expect(surface.handleEscape).not.toHaveBeenCalled();
        expect(placeTextBox).not.toHaveBeenCalled();
    });
});
