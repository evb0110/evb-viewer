import type { IPoint2D } from '@contracts/geometry';
import {
    getRectCenter,
    toRectFromCenter,
    type IImagePlacementRectPx,
} from '@app/modules/pdf-viewer/engine/pdf-image-placement-sizing/pdfImagePlacementGeometry';

interface IImagePlacementPointerRotateOptions {
    originRectPx: IImagePlacementRectPx;
    containerOrigin: IPoint2D;
    originRotationDegrees?: number;
    startClientX: number;
    startClientY: number;
    clientX: number;
    clientY: number;
    shiftKey?: boolean;
    snapStepDegrees?: number;
}

const DEFAULT_ROTATION_SNAP_STEP_DEGREES = 15;
const ROTATION_EPSILON = 0.0001;

function normalizeRotationDegrees(value: number) {
    if (!Number.isFinite(value)) {
        return 0;
    }

    let normalized = ((value % 360) + 360) % 360;
    if (normalized > 180) {
        normalized -= 360;
    }
    return Math.abs(normalized) < ROTATION_EPSILON ? 0 : normalized;
}

function getShortestAngleDelta(deltaDegrees: number) {
    let normalized = ((((deltaDegrees + 180) % 360) + 360) % 360) - 180;
    if (normalized === -180 && deltaDegrees > 0) {
        normalized = 180;
    }
    return normalized;
}

function getPointerAngleFromCenter(center: IPoint2D, clientX: number, clientY: number) {
    return (Math.atan2(clientY - center.y, clientX - center.x) * 180) / Math.PI;
}

export function rotateImagePlacementRect(options: IImagePlacementPointerRotateOptions) {
    const {
        originRectPx,
        containerOrigin,
        originRotationDegrees = 0,
        startClientX,
        startClientY,
        clientX,
        clientY,
        shiftKey = false,
        snapStepDegrees = DEFAULT_ROTATION_SNAP_STEP_DEGREES,
    } = options;
    const center = getRectCenter(originRectPx);
    const viewportCenter = {
        x: center.x + containerOrigin.x,
        y: center.y + containerOrigin.y,
    };
    const startAngle = getPointerAngleFromCenter(viewportCenter, startClientX, startClientY);
    const nextAngle = getPointerAngleFromCenter(viewportCenter, clientX, clientY);
    const angleDelta = getShortestAngleDelta(nextAngle - startAngle);
    const rawRotation = normalizeRotationDegrees(originRotationDegrees + angleDelta);
    const rotationDegrees =
        shiftKey && Number.isFinite(snapStepDegrees) && snapStepDegrees > 0
            ? normalizeRotationDegrees(Math.round(rawRotation / snapStepDegrees) * snapStepDegrees)
            : rawRotation;

    return {
        rectPx: toRectFromCenter(center, originRectPx.width, originRectPx.height),
        rotationDegrees,
    };
}
