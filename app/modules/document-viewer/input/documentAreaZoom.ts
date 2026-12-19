import { isMacClientPlatform } from '@app/utils/clientPlatform';
import { getRectHeight, getRectWidth, type IClientRect } from '@app/modules/document-viewer/regionGeometry';
import { clampDocumentManualZoom } from '@app/modules/document-viewer/zoomPolicy';

/** A drag shorter than this on either axis is a click, not an area. */
export const DOCUMENT_AREA_ZOOM_MIN_SIZE_PX = 8;
const AREA_ZOOM_SCALE_EPSILON = 0.001;

/**
 * The modifier that zooms with the wheel also zooms to a dragged area:
 * Command on macOS, where Control-click is a right click, and Control
 * elsewhere.
 */
export function isDocumentAreaZoomModifier(
    event: Pick<MouseEvent, 'altKey' | 'ctrlKey' | 'metaKey' | 'shiftKey'>,
    isMac = isMacClientPlatform(),
) {
    if (event.altKey || event.shiftKey) {
        return false;
    }
    return isMac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
}

/** The viewport's client box in client coordinates: its content area, scrollbars excluded. */
export function readDocumentViewportClientBox(
    viewport: Pick<HTMLElement, 'clientHeight' | 'clientLeft' | 'clientTop' | 'clientWidth' | 'getBoundingClientRect'>,
): IClientRect {
    const box = viewport.getBoundingClientRect();
    const left = box.left + viewport.clientLeft;
    const top = box.top + viewport.clientTop;
    return {
        left,
        top,
        right: left + viewport.clientWidth,
        bottom: top + viewport.clientHeight,
    };
}

export interface IDocumentAreaZoomTarget {
    /** The custom scale at which the area fills the viewport. */
    scale: number;
    /** The area's centre, relative to the viewport's client box. */
    center: { x: number; y: number };
}

/**
 * The zoom that makes an area of the view fill the viewport: the area grows
 * until it meets the viewport's edges on one axis, and its centre is the
 * point placed at the viewport's centre. None when the area is too small to
 * be a drag or the scale cannot grow.
 */
export function resolveDocumentAreaZoomTarget(
    viewportBox: IClientRect,
    area: IClientRect,
    startZoom: number,
): IDocumentAreaZoomTarget | null {
    const viewportWidth = getRectWidth(viewportBox);
    const viewportHeight = getRectHeight(viewportBox);
    const left = Math.max(area.left, viewportBox.left);
    const top = Math.max(area.top, viewportBox.top);
    const width = Math.min(area.right, viewportBox.right) - left;
    const height = Math.min(area.bottom, viewportBox.bottom) - top;
    if (
        !(startZoom > 0) ||
        !Number.isFinite(startZoom) ||
        viewportWidth <= 0 ||
        viewportHeight <= 0 ||
        width < DOCUMENT_AREA_ZOOM_MIN_SIZE_PX ||
        height < DOCUMENT_AREA_ZOOM_MIN_SIZE_PX
    ) {
        return null;
    }
    const scale = clampDocumentManualZoom(startZoom * Math.min(viewportWidth / width, viewportHeight / height));
    if (scale - startZoom < AREA_ZOOM_SCALE_EPSILON) {
        return null;
    }
    return {
        scale,
        center: {
            x: left - viewportBox.left + width / 2,
            y: top - viewportBox.top + height / 2,
        },
    };
}
