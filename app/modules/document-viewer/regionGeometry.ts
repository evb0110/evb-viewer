import { clamp } from 'es-toolkit/math';

export interface IClientRect {
    left: number;
    top: number;
    right: number;
    bottom: number;
}

export interface IClientPoint {
    clientX: number;
    clientY: number;
}

export interface ILocalRect {
    x: number;
    y: number;
    width: number;
    height: number;
}

export interface IOverlayRect {
    left: number;
    top: number;
    width: number;
    height: number;
}

const KEYBOARD_SELECTION_WIDTH_RATIO = 0.25;
const KEYBOARD_SELECTION_HEIGHT_RATIO = 0.25;
const KEYBOARD_SELECTION_STEP = 8;

export function getRectWidth(rect: IClientRect) {
    return Math.max(0, rect.right - rect.left);
}

export function getRectHeight(rect: IClientRect) {
    return Math.max(0, rect.bottom - rect.top);
}

export function toClientRect(rect: DOMRect): IClientRect {
    return {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };
}

export function toLocalRect(rect: IClientRect, overlayRect: IOverlayRect): ILocalRect {
    return {
        x: rect.left - overlayRect.left,
        y: rect.top - overlayRect.top,
        width: getRectWidth(rect),
        height: getRectHeight(rect),
    };
}

export function normalizeClientRect(startX: number, startY: number, endX: number, endY: number): IClientRect {
    return {
        left: Math.min(startX, endX),
        top: Math.min(startY, endY),
        right: Math.max(startX, endX),
        bottom: Math.max(startY, endY),
    };
}

export function intersectClientRects(a: IClientRect, b: IClientRect): IClientRect | null {
    const intersection: IClientRect = {
        left: Math.max(a.left, b.left),
        top: Math.max(a.top, b.top),
        right: Math.min(a.right, b.right),
        bottom: Math.min(a.bottom, b.bottom),
    };

    return getRectWidth(intersection) > 0 && getRectHeight(intersection) > 0 ? intersection : null;
}

export function unionClientRects(a: IClientRect, b: IClientRect): IClientRect {
    return {
        left: Math.min(a.left, b.left),
        top: Math.min(a.top, b.top),
        right: Math.max(a.right, b.right),
        bottom: Math.max(a.bottom, b.bottom),
    };
}

export function clampClientPointToRect(point: IClientPoint, rect: IClientRect): IClientPoint {
    return {
        clientX: clamp(point.clientX, rect.left, rect.right),
        clientY: clamp(point.clientY, rect.top, rect.bottom),
    };
}

export function clampKeyboardSelection(selection: IClientRect, bounds: IClientRect): IClientRect {
    const width = Math.min(getRectWidth(selection), getRectWidth(bounds));
    const height = Math.min(getRectHeight(selection), getRectHeight(bounds));
    const left = Math.min(Math.max(selection.left, bounds.left), bounds.right - width);
    const top = Math.min(Math.max(selection.top, bounds.top), bounds.bottom - height);
    return {
        left,
        top,
        right: left + width,
        bottom: top + height,
    };
}

export function createKeyboardSelection(bounds: IClientRect, minimumSize: number): IClientRect {
    const width = Math.max(minimumSize, getRectWidth(bounds) * KEYBOARD_SELECTION_WIDTH_RATIO);
    const height = Math.max(minimumSize, getRectHeight(bounds) * KEYBOARD_SELECTION_HEIGHT_RATIO);
    return clampKeyboardSelection(
        {
            left: bounds.left + (getRectWidth(bounds) - width) / 2,
            top: bounds.top + (getRectHeight(bounds) - height) / 2,
            right: bounds.left + (getRectWidth(bounds) + width) / 2,
            bottom: bounds.top + (getRectHeight(bounds) + height) / 2,
        },
        bounds,
    );
}

export function updateKeyboardSelection(
    selection: IClientRect,
    bounds: IClientRect,
    event: KeyboardEvent,
    minimumSize: number,
): IClientRect {
    const direction = event.key === 'ArrowLeft' || event.key === 'ArrowUp' ? -1 : 1;
    if (event.shiftKey) {
        const width = Math.max(
            minimumSize,
            getRectWidth(selection) + (event.key === 'ArrowLeft' || event.key === 'ArrowRight' ? direction * KEYBOARD_SELECTION_STEP : 0),
        );
        const height = Math.max(
            minimumSize,
            getRectHeight(selection) + (event.key === 'ArrowUp' || event.key === 'ArrowDown' ? direction * KEYBOARD_SELECTION_STEP : 0),
        );
        return clampKeyboardSelection(
            {
                left: selection.left,
                top: selection.top,
                right: selection.left + width,
                bottom: selection.top + height,
            },
            bounds,
        );
    }

    const deltaX = event.key === 'ArrowLeft' || event.key === 'ArrowRight' ? direction * KEYBOARD_SELECTION_STEP : 0;
    const deltaY = event.key === 'ArrowUp' || event.key === 'ArrowDown' ? direction * KEYBOARD_SELECTION_STEP : 0;
    return clampKeyboardSelection(
        {
            left: selection.left + deltaX,
            top: selection.top + deltaY,
            right: selection.right + deltaX,
            bottom: selection.bottom + deltaY,
        },
        bounds,
    );
}
