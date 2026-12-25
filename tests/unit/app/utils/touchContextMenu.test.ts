// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    ensureTouchContextMenuTracking,
    isTouchContextMenuEvent,
    resetTouchContextMenuTrackingForTests,
} from '@app/utils/touchContextMenu';

function createContextMenuEvent(extras: Record<string, unknown> = {}) {
    const event = new MouseEvent('contextmenu', {
        bubbles: true,
        cancelable: true,
    });
    for (const [key, value] of Object.entries(extras)) {
        Object.defineProperty(event, key, {
            value,
            configurable: true,
        });
    }
    return event;
}

describe('touchContextMenu', () => {
    afterEach(() => {
        resetTouchContextMenuTrackingForTests();
        vi.useRealTimers();
    });

    it('detects touch contextmenu events via pointerType and sourceCapabilities', () => {
        expect(isTouchContextMenuEvent(createContextMenuEvent({ pointerType: 'touch' }))).toBe(true);
        expect(isTouchContextMenuEvent(createContextMenuEvent({ pointerType: 'mouse' }))).toBe(false);
        expect(isTouchContextMenuEvent(createContextMenuEvent({ sourceCapabilities: { firesTouchEvents: true } }))).toBe(true);
        expect(isTouchContextMenuEvent(createContextMenuEvent())).toBe(false);
    });

    it('falls back to recent touch modality for browsers emitting plain MouseEvents, while respecting mouse and keyboard input', () => {
        vi.useFakeTimers({ toFake: ['Date'] });
        ensureTouchContextMenuTracking();

        document.dispatchEvent(new Event('touchstart'));
        expect(isTouchContextMenuEvent(createContextMenuEvent())).toBe(true);
        expect(isTouchContextMenuEvent(createContextMenuEvent({ pointerType: 'mouse' }))).toBe(false);

        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'ContextMenu' }));
        expect(isTouchContextMenuEvent(createContextMenuEvent())).toBe(false);

        document.dispatchEvent(new PointerEvent('pointerdown', { pointerType: 'touch' }));
        expect(isTouchContextMenuEvent(createContextMenuEvent())).toBe(true);

        document.dispatchEvent(new PointerEvent('pointerdown', { pointerType: 'mouse' }));
        expect(isTouchContextMenuEvent(createContextMenuEvent())).toBe(false);

        document.dispatchEvent(new Event('touchstart'));
        const touchedAt = Date.now();
        vi.setSystemTime(touchedAt + 2_500);
        expect(isTouchContextMenuEvent(createContextMenuEvent())).toBe(true);
        vi.setSystemTime(touchedAt + 2_501);
        expect(isTouchContextMenuEvent(createContextMenuEvent())).toBe(false);
    });
});
