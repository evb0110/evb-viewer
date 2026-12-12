import type { TDocumentViewMode } from '@contracts/shared';
import { createWheelFlipGate } from '@app/modules/document-viewer/single-page-wheel/createWheelFlipGate';
import {
    canScrollWithinPageBounds,
    resolveWheelDirection,
    resolveWheelTargetPage,
} from '@app/modules/document-viewer/single-page-wheel/singlePageWheelNavigation';

interface IPageSourcePagedWheelState {
    container: HTMLElement | null;
    continuousScroll: boolean;
    currentPage: number;
    pageCount: number;
    pageHeights: readonly number[];
    viewMode: TDocumentViewMode;
}

interface IPageSourceWheelEvent {
    cancelable?: boolean;
    deltaMode?: number;
    deltaX: number;
    deltaY: number;
    momentum?: boolean;
    timeStamp?: number;
    preventDefault(): void;
}

export function createPageSourcePagedWheelNavigation(pageGutterPx: number) {
    const wheelFlipGate = createWheelFlipGate();
    let cursorPage: number | null = null;

    function reset() {
        cursorPage = null;
        wheelFlipGate.reset();
    }

    function handle(event: IPageSourceWheelEvent, state: IPageSourcePagedWheelState, deltaPx = event.deltaY) {
        if (state.continuousScroll || !state.container) {
            return null;
        }
        if (deltaPx === 0 || Math.abs(event.deltaY) < Math.abs(event.deltaX)) {
            if (wheelFlipGate.consumeGestureJitter(event)) {
                event.preventDefault();
            }
            return null;
        }
        const desiredPage = cursorPage ?? state.currentPage;
        const pageHeight = state.pageHeights[desiredPage - 1];
        if (pageHeight === undefined) {
            return null;
        }
        const direction = resolveWheelDirection(deltaPx);
        const bounds = {
            min: 0,
            max: Math.max(0, pageHeight + pageGutterPx * 2 - state.container.clientHeight),
        };
        if (canScrollWithinPageBounds(state.container, bounds, direction)) {
            wheelFlipGate.recordInteriorScroll(event, deltaPx);
            return null;
        }
        event.preventDefault();
        if (wheelFlipGate.shouldBlockFlip(event, deltaPx)) {
            return null;
        }
        const target = resolveWheelTargetPage(desiredPage, state.viewMode, state.pageCount, direction);
        if (target === desiredPage) {
            return null;
        }
        cursorPage = target;
        wheelFlipGate.recordFlip(event, deltaPx);
        return target;
    }

    return {
        handle,
        reset,
    };
}
