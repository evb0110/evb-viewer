import { clamp } from 'es-toolkit/math';

export interface IImagePlacementClientBox {
    left: number;
    top: number;
    right: number;
    bottom: number;
}

export interface IImagePlacementControlsPositionInput {
    /** The placement frame, which the controls are positioned against. */
    frame: IImagePlacementClientBox;
    /** Everything the image draws: the frame, its rotated preview and the rotate handle. */
    occupied: IImagePlacementClientBox;
    /** The scroll viewport's client box, scrollbars excluded. */
    visible: IImagePlacementClientBox;
    controlsWidth: number;
    controlsHeight: number;
    /** Gap between the image and the bar, and between the bar and the viewport edge. */
    gapPx: number;
}

export interface IImagePlacementControlsPosition {
    /** Offsets from the frame's top-left corner. */
    left: number;
    top: number;
    side: 'above' | 'below';
}

function intersects(a: IImagePlacementClientBox, b: IImagePlacementClientBox) {
    return a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top;
}

function clampToRange(value: number, min: number, max: number) {
    return max >= min ? clamp(value, min, max) : min;
}

/**
 * Keeps the Cancel and Apply bar inside the visible viewport. The bar sits
 * below the image, flips above it when below would leave the viewport, and is
 * clamped inline so a small image at the right page edge keeps Apply on screen.
 * An image scrolled fully out of view keeps the bar beside it (null).
 */
export function resolveImagePlacementControlsPosition(input: IImagePlacementControlsPositionInput): IImagePlacementControlsPosition | null {
    const { frame, occupied, visible, controlsWidth, controlsHeight, gapPx } = input;
    if (visible.right <= visible.left || visible.bottom <= visible.top || !intersects(occupied, visible)) {
        return null;
    }

    const minTop = visible.top + gapPx;
    const maxTop = visible.bottom - gapPx - controlsHeight;
    const belowTop = occupied.bottom + gapPx;
    const aboveTop = occupied.top - gapPx - controlsHeight;
    const side = belowTop > maxTop && aboveTop >= minTop ? 'above' : 'below';
    const top = clampToRange(side === 'above' ? aboveTop : belowTop, minTop, maxTop);
    const left = clampToRange(frame.left, visible.left + gapPx, visible.right - gapPx - controlsWidth);

    return {
        left: left - frame.left,
        top: top - frame.top,
        side,
    };
}
