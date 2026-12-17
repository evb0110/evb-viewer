import type { ILocalRect } from '@app/modules/document-viewer/public/regionGeometry';
import type { ISnipPointerPayload } from '@app/modules/pdf-viewer/engine/pdfRegionDrag';
import { getEventCurrentTarget } from '@app/utils/getEventCurrentTarget';

export interface IRegionSelectionOverlayBaseProps {
    active: boolean;
    selectionRect: ILocalRect | null;
    hintLabel: string;
}

export interface IRegionSelectionOverlayEmits {
    (e: 'pointer-start', payload: ISnipPointerPayload): void;
    (e: 'pointer-move', payload: ISnipPointerPayload): void;
    (e: 'pointer-end', payload: ISnipPointerPayload): void;
    (e: 'cancel'): void;
}

function buildPointerPayload(event: PointerEvent): ISnipPointerPayload | null {
    const target = getEventCurrentTarget(event, HTMLElement);
    if (!target) {
        return null;
    }

    const rect = target.getBoundingClientRect();
    return {
        clientX: event.clientX,
        clientY: event.clientY,
        overlayRect: {
            left: rect.left,
            top: rect.top,
            width: rect.width,
            height: rect.height,
        },
    };
}

export const usePdfRegionSelectionOverlay = (isActive: () => boolean, emit: IRegionSelectionOverlayEmits) => {
    function handlePointerDown(event: PointerEvent) {
        if (!isActive() || event.button !== 0) {
            return;
        }

        getEventCurrentTarget(event, HTMLElement)?.setPointerCapture(event.pointerId);
        const payload = buildPointerPayload(event);
        if (payload) {
            emit('pointer-start', payload);
        }
    }

    function handlePointerMove(event: PointerEvent) {
        if (!isActive()) {
            return;
        }
        const payload = buildPointerPayload(event);
        if (payload) {
            emit('pointer-move', payload);
        }
    }

    function handlePointerUp(event: PointerEvent) {
        if (!isActive() || event.button !== 0) {
            return;
        }
        const payload = buildPointerPayload(event);
        if (payload) {
            emit('pointer-end', payload);
        }
    }

    function handleContextMenu(event: MouseEvent) {
        if (!isActive()) {
            return;
        }
        event.preventDefault();
        emit('cancel');
    }

    function handleWheel(event: WheelEvent) {
        if (!isActive()) {
            return;
        }
        event.preventDefault();
    }

    return {
        handlePointerDown,
        handlePointerMove,
        handlePointerUp,
        handleContextMenu,
        handleWheel,
    };
};
