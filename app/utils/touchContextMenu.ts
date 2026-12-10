interface IContextMenuEventLike extends Event {
    pointerType?: string;
    sourceCapabilities?: {
        firesTouchEvents?: boolean;
    };
}

type TRecentInputModality = 'touch' | 'mouse' | 'keyboard';

// Long-press gestures typically fire `contextmenu` within 400–800 ms, though
// a slow hold on some Android browsers can exceed a second.
const RECENT_TOUCH_CONTEXT_MENU_WINDOW_MS = 2500;

let lastInputModality: TRecentInputModality | null = null;
let lastTouchTimestamp = 0;
let trackerAttached = false;

function recordTouchInput() {
    lastInputModality = 'touch';
    lastTouchTimestamp = Date.now();
}

function handleDocumentPointerDown(event: PointerEvent) {
    if (event.pointerType === 'touch') {
        recordTouchInput();
        return;
    }
    if (event.pointerType) {
        lastInputModality = 'mouse';
    }
}

function handleDocumentKeyDown() {
    lastInputModality = 'keyboard';
}

/**
 * Ensures the lightweight document-level input-modality tracker is attached
 * once so browsers that emit a plain `MouseEvent` for touch `contextmenu`
 * (such as Firefox Android) can still be distinguished from mouse or keyboard
 * context menus.
 */
export function ensureTouchContextMenuTracking() {
    if (trackerAttached || typeof document === 'undefined') {
        return;
    }
    trackerAttached = true;
    document.addEventListener('touchstart', recordTouchInput, {
        capture: true,
        passive: true,
    });
    document.addEventListener('pointerdown', handleDocumentPointerDown, {
        capture: true,
        passive: true,
    });
    document.addEventListener('keydown', handleDocumentKeyDown, {
        capture: true,
        passive: true,
    });
}

/**
 * Returns true when a `contextmenu` event originated from a touch long-press
 * rather than a desktop mouse right-click or keyboard shortcut.
 */
export function isTouchContextMenuEvent(event: Event): boolean {
    const candidate = event as IContextMenuEventLike;
    if (typeof candidate.pointerType === 'string' && candidate.pointerType.length > 0) {
        return candidate.pointerType === 'touch';
    }
    if (candidate.sourceCapabilities?.firesTouchEvents === true) {
        return true;
    }
    return lastInputModality === 'touch' && Date.now() - lastTouchTimestamp <= RECENT_TOUCH_CONTEXT_MENU_WINDOW_MS;
}

/** Test-only reset for the module-level modality tracker. */
export function resetTouchContextMenuTrackingForTests() {
    lastInputModality = null;
    lastTouchTimestamp = 0;
    if (trackerAttached && typeof document !== 'undefined') {
        document.removeEventListener('touchstart', recordTouchInput, true);
        document.removeEventListener('pointerdown', handleDocumentPointerDown, true);
        document.removeEventListener('keydown', handleDocumentKeyDown, true);
        trackerAttached = false;
    }
}
