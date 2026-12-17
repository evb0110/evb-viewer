import type { IClientPoint, IClientRect, IOverlayRect } from '@app/modules/document-viewer/public/regionGeometry';
import {
    clampClientPointToRect,
    clampKeyboardSelection,
    getRectHeight,
    getRectWidth,
    normalizeClientRect,
    toClientRect,
    toLocalRect,
} from '@app/modules/document-viewer/public/regionGeometry';

export function getElementOverlayRect(element: HTMLElement | null): IOverlayRect | null {
    if (!element) {
        return null;
    }
    const rect = toClientRect(element.getBoundingClientRect());
    return {
        left: rect.left,
        top: rect.top,
        width: getRectWidth(rect),
        height: getRectHeight(rect),
    };
}

export function rebaseKeyboardSelectionRect(selection: IClientRect, previousBounds: IClientRect, nextBounds: IClientRect): IClientRect {
    const previousWidth = getRectWidth(previousBounds);
    const previousHeight = getRectHeight(previousBounds);
    const nextWidth = getRectWidth(nextBounds);
    const nextHeight = getRectHeight(nextBounds);
    const rebased =
        previousWidth > 0 && previousHeight > 0 && nextWidth > 0 && nextHeight > 0
            ? {
                  left: nextBounds.left + ((selection.left - previousBounds.left) * nextWidth) / previousWidth,
                  right: nextBounds.left + ((selection.right - previousBounds.left) * nextWidth) / previousWidth,
                  top: nextBounds.top + ((selection.top - previousBounds.top) * nextHeight) / previousHeight,
                  bottom: nextBounds.top + ((selection.bottom - previousBounds.top) * nextHeight) / previousHeight,
              }
            : {
                  left: selection.left + nextBounds.left - previousBounds.left,
                  right: selection.right + nextBounds.left - previousBounds.left,
                  top: selection.top + nextBounds.top - previousBounds.top,
                  bottom: selection.bottom + nextBounds.top - previousBounds.top,
              };
    return clampKeyboardSelection(rebased, nextBounds);
}

export interface ISnipPointerPayload {
    clientX: number;
    clientY: number;
    overlayRect: IOverlayRect;
}

function toClientPoint(payload: IClientPoint): IClientPoint {
    return {
        clientX: payload.clientX,
        clientY: payload.clientY,
    };
}

function hasActiveSelectionDrag(state: string, startPoint: IClientPoint | null): startPoint is IClientPoint {
    return state === 'selecting' && startPoint !== null;
}

export function createSelectionRectFromPointerDrag(payload: ISnipPointerPayload, startPoint: IClientPoint, clampRect?: IClientRect) {
    const start = clampRect ? clampClientPointToRect(startPoint, clampRect) : startPoint;
    const end = clampRect ? clampClientPointToRect(payload, clampRect) : payload;
    const clientRect = normalizeClientRect(start.clientX, start.clientY, end.clientX, end.clientY);

    return {
        clientRect,
        localRect: toLocalRect(clientRect, payload.overlayRect),
    };
}

interface ISelectionPointerDragHandlersOptions {
    getState: () => string;
    getStartPoint: () => IClientPoint | null;
    setStartPoint: (point: IClientPoint) => void;
    updateSelection: (payload: ISnipPointerPayload, startPoint: IClientPoint) => void;
    onStart?: (payload: ISnipPointerPayload, startPoint: IClientPoint) => void;
    onEnd: (payload: ISnipPointerPayload, startPoint: IClientPoint) => void;
}

export function createSelectionPointerDragHandlers(options: ISelectionPointerDragHandlersOptions) {
    function getActiveStartPoint() {
        const startPoint = options.getStartPoint();
        return hasActiveSelectionDrag(options.getState(), startPoint) ? startPoint : null;
    }

    return {
        onPointerStart(payload: ISnipPointerPayload) {
            if (options.getState() !== 'selecting') {
                return;
            }

            const startPoint = toClientPoint(payload);
            options.setStartPoint(startPoint);
            options.onStart?.(payload, startPoint);
            options.updateSelection(payload, startPoint);
        },
        onPointerMove(payload: ISnipPointerPayload) {
            const startPoint = getActiveStartPoint();
            if (!startPoint) {
                return;
            }

            options.updateSelection(payload, startPoint);
        },
        onPointerEnd(payload: ISnipPointerPayload) {
            const startPoint = getActiveStartPoint();
            if (!startPoint) {
                return;
            }

            options.onEnd(payload, startPoint);
        },
    };
}
