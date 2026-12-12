import type { IPoint2D } from '@contracts/geometry';

export interface IImagePlacementDimensions {
    width: number;
    height: number;
}

export interface IImagePlacementContainerRect {
    left: number;
    top: number;
    width: number;
    height: number;
}

export interface IImagePlacementRectPx {
    left: number;
    top: number;
    width: number;
    height: number;
}

export type TImagePlacementResizeHandle = 'nw' | 'n' | 'ne' | 'e' | 'se' | 's' | 'sw' | 'w';

export const IMAGE_PLACEMENT_HANDLE_VECTORS: Record<TImagePlacementResizeHandle, IPoint2D> = {
    n: {
        x: 0,
        y: -1,
    },
    ne: {
        x: 1,
        y: -1,
    },
    e: {
        x: 1,
        y: 0,
    },
    se: {
        x: 1,
        y: 1,
    },
    s: {
        x: 0,
        y: 1,
    },
    sw: {
        x: -1,
        y: 1,
    },
    w: {
        x: -1,
        y: 0,
    },
    nw: {
        x: -1,
        y: -1,
    },
};

export function toRadians(degrees: number) {
    return (degrees * Math.PI) / 180;
}

export function rotateLocalVector(point: IPoint2D, rotationDegrees: number): IPoint2D {
    const radians = toRadians(rotationDegrees);
    const cos = Math.cos(radians);
    const sin = Math.sin(radians);

    return {
        x: point.x * cos - point.y * sin,
        y: point.x * sin + point.y * cos,
    };
}

export function getRectCenter(rect: IImagePlacementRectPx): IPoint2D {
    return {
        x: rect.left + rect.width / 2,
        y: rect.top + rect.height / 2,
    };
}

export function toRectFromCenter(center: IPoint2D, width: number, height: number): IImagePlacementRectPx {
    return {
        left: center.x - width / 2,
        top: center.y - height / 2,
        width,
        height,
    };
}

export function getHandleWorldPoint(rectPx: IImagePlacementRectPx, handle: TImagePlacementResizeHandle, rotationDegrees: number): IPoint2D {
    const center = getRectCenter(rectPx);
    const handleVector = IMAGE_PLACEMENT_HANDLE_VECTORS[handle];
    const worldOffset = rotateLocalVector(
        {
            x: (handleVector.x * rectPx.width) / 2,
            y: (handleVector.y * rectPx.height) / 2,
        },
        rotationDegrees,
    );

    return {
        x: center.x + worldOffset.x,
        y: center.y + worldOffset.y,
    };
}

export function getImagePlacementResizeHandleViewportPosition(
    rectPx: IImagePlacementRectPx,
    handle: TImagePlacementResizeHandle,
    rotationDegrees: number,
    containerOrigin: IPoint2D,
): IPoint2D {
    const world = getHandleWorldPoint(rectPx, handle, rotationDegrees);
    return {
        x: world.x + containerOrigin.x,
        y: world.y + containerOrigin.y,
    };
}

export function getImagePlacementRotateHandleViewportPosition(
    rectPx: IImagePlacementRectPx,
    rotationDegrees: number,
    containerOrigin: IPoint2D,
    handleOffsetPx: number,
): IPoint2D {
    const center = getRectCenter(rectPx);
    const worldOffset = rotateLocalVector(
        {
            x: 0,
            y: -(rectPx.height / 2 + handleOffsetPx),
        },
        rotationDegrees,
    );
    return {
        x: center.x + worldOffset.x + containerOrigin.x,
        y: center.y + worldOffset.y + containerOrigin.y,
    };
}
