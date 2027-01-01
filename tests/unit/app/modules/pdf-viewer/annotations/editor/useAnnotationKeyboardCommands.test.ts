// @vitest-environment happy-dom
import { describe, expect, it, vi } from 'vitest';
import { shallowRef } from 'vue';
import { useAnnotationKeyboardCommands } from '@app/modules/pdf-viewer/annotations/editor/useAnnotationKeyboardCommands';
import { asAnnotationId } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';

function harness() {
    return {
        selectedIds: shallowRef(new Set([asAnnotationId('one')])),
        deleteSelection: vi.fn(),
        nudgeSelection: vi.fn(),
        nudgeSelectionByPdfPoints: vi.fn(),
        undo: vi.fn(() => true),
        redo: vi.fn(() => true),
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
        expect(key('ArrowRight', { shiftKey: true }).defaultPrevented).toBe(true);
        expect(key('z', { ctrlKey: true }).defaultPrevented).toBe(true);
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

    it('lets unhandled Ctrl+Y pass through without preventing default, matching Ctrl/Cmd+Shift+Z', () => {
        const surface = harness();
        surface.redo.mockReturnValueOnce(false).mockReturnValueOnce(true);
        const commands = useAnnotationKeyboardCommands({ surface });
        const pressCtrlY = () => {
            let prevented = false;
            const stopPropagation = vi.fn();
            const event = {
                key: 'y',
                altKey: false,
                ctrlKey: true,
                metaKey: false,
                shiftKey: false,
                target: null,
                preventDefault: () => {
                    prevented = true;
                },
                stopPropagation,
                get defaultPrevented() {
                    return prevented;
                },
            };
            const handled = commands.handleKeydown(event);
            return { handled, event, stopPropagation };
        };

        const unhandled = pressCtrlY();
        expect(unhandled.handled).toBe(false);
        expect(unhandled.event.defaultPrevented).toBe(false);
        expect(unhandled.stopPropagation).not.toHaveBeenCalled();

        const handled = pressCtrlY();
        expect(handled.handled).toBe(true);
        expect(handled.event.defaultPrevented).toBe(true);
        expect(handled.stopPropagation).toHaveBeenCalledOnce();
    });
});
