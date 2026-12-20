import type { TPaneDirection } from '@contracts/editorPanes';
import type { Ref } from 'vue';
import { useEventListener } from '@vueuse/core';
import { getEventCurrentTarget } from '@app/utils/getEventCurrentTarget';

interface ISlot {
    left: number;
    width: number;
    centerX: number;
}

interface ITabListSnapshot {
    paneId: string;
    rect: DOMRect;
    tabs: { element: HTMLElement; centerX: number }[];
    content: HTMLElement;
    bounds: DOMRect;
}

interface ITabDrop {
    paneId: string;
    direction?: TPaneDirection;
    index?: number;
}

// The nearest outer quarter previews a split. The center never changes
// the layout, even if the pointer crossed an edge on its way there.
function edgeAt(rect: DOMRect, x: number, y: number): TPaneDirection | null {
    const dx = (x - rect.left) / rect.width;
    const dy = (y - rect.top) / rect.height;
    const distance = Math.min(dx, dy, 1 - dx, 1 - dy);
    if (distance < 0 || distance > 0.25) {
        return null;
    }
    if (distance === dx) {
        return 'left';
    }
    if (distance === dy) {
        return 'up';
    }
    return distance === 1 - dx ? 'right' : 'down';
}

const THRESHOLD = 5;
const CLICK_SUPPRESS_MS = 300;
const DRAG_PREVIEW_Z_INDEX = '2147483647';

export const useTabDragReorder = (
    containerRef: Ref<HTMLElement | null>,
    onReorder: (fromIndex: number, toIndex: number) => void,
    onDragStart?: (index: number) => void,
    onDrop?: (tabId: string, target: ITabDrop) => void,
) => {
    const isDragging = ref(false);
    const dragIndex = ref(-1);

    let slots: ISlot[] = [];
    let targetIndex = -1;
    let pointerStartX = 0;
    let pointerStartY = 0;
    let marker: HTMLElement | null = null;
    let tabElements: HTMLElement[] = [];
    const activePointerTarget = shallowRef<HTMLElement | null>(null);
    let lastDragEndTime = 0;
    let dragPreviewEl: HTMLElement | null = null;
    let draggedSourceEl: HTMLElement | null = null;
    let draggedSourceVisibility = '';
    let externalShiftElements: HTMLElement[] = [];
    let externalShiftDistance = 0;
    let sourceRect: DOMRect | null = null;
    let tabListSnapshots: ITabListSnapshot[] = [];

    function captureSlots() {
        const el = containerRef.value;
        if (!el) {
            tabElements = [];
            slots = [];
            sourceRect = null;
            tabListSnapshots = [];
            return;
        }
        tabElements = Array.from(el.querySelectorAll<HTMLElement>('[data-tab-id]'));
        slots = tabElements.map((tab) => {
            const rect = tab.getBoundingClientRect();
            return {
                left: rect.left,
                width: rect.width,
                centerX: rect.left + rect.width / 2,
            };
        });
        sourceRect = el.getBoundingClientRect();
        const host = el.closest('.editor-panes-host');
        tabListSnapshots = Array.from(host?.querySelectorAll<HTMLElement>('[data-editor-pane-slot] > [data-editor-pane-id]') ?? []).flatMap(
            (pane) => {
                const paneId = pane.dataset.editorPaneId;
                const bar = pane.querySelector<HTMLElement>('.tab-bar');
                const content = pane.querySelector<HTMLElement>('.editor-pane-content');
                if (!paneId || !bar || !content || !bar.offsetWidth) {
                    return [];
                }
                return [
                    {
                        paneId,
                        rect: bar.getBoundingClientRect(),
                        content,
                        bounds: content.getBoundingClientRect(),
                        tabs: Array.from(bar.querySelectorAll<HTMLElement>('[data-tab-id]'), (element) => {
                            const rect = element.getBoundingClientRect();
                            return { element, centerX: rect.left + rect.width / 2 };
                        }),
                    },
                ];
            },
        );
    }

    function isBetween(i: number, from: number, to: number) {
        if (from < to) {
            return i > from && i <= to;
        }
        if (from > to) {
            return i >= to && i < from;
        }
        return false;
    }

    function calcTargetIndex(deltaX: number) {
        const dragSlot = slots[dragIndex.value];
        if (!dragSlot) {
            return dragIndex.value;
        }

        const visualLeft = dragSlot.left + deltaX;
        const visualRight = visualLeft + dragSlot.width;

        if (deltaX > 0) {
            let target = dragIndex.value;
            for (let i = dragIndex.value + 1; i < slots.length; i++) {
                const slot = slots[i];
                if (slot && visualRight > slot.centerX) {
                    target = i;
                }
            }
            return target;
        }

        if (deltaX < 0) {
            let target = dragIndex.value;
            for (let i = dragIndex.value - 1; i >= 0; i--) {
                const slot = slots[i];
                if (slot && visualLeft < slot.centerX) {
                    target = i;
                }
            }
            return target;
        }

        return dragIndex.value;
    }

    function applyShifts() {
        const dragSlot = slots[dragIndex.value];
        if (!dragSlot) {
            return;
        }

        for (let i = 0; i < tabElements.length; i++) {
            if (i === dragIndex.value) {
                continue;
            }

            const el = tabElements[i];
            if (!el) {
                continue;
            }
            if (isBetween(i, dragIndex.value, targetIndex)) {
                const direction = targetIndex > dragIndex.value ? -1 : 1;
                el.style.transform = `translateX(${direction * dragSlot.width}px)`;
                el.style.transition = 'transform 200ms ease';
            } else {
                el.style.transition = 'transform 200ms ease';
                el.style.transform = '';
            }
        }
    }

    function clearExternalShifts() {
        for (const el of externalShiftElements) {
            el.style.transform = '';
            el.style.transition = '';
        }
        externalShiftElements = [];
        externalShiftDistance = 0;
    }

    function clearMarker() {
        if (marker) {
            delete marker.dataset.splitPreview;
            marker = null;
        }
    }

    function targetAt(x: number, y: number): ITabDrop | null {
        clearMarker();
        for (const snapshot of tabListSnapshots) {
            const { rect, bounds, paneId, tabs, content } = snapshot;
            if (x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom) {
                const before = tabs.findIndex((tab) => x < tab.centerX);
                const index = before < 0 ? tabs.length : before;
                applyExternalShifts(
                    tabs.slice(index).map((tab) => tab.element),
                    slots[dragIndex.value]?.width ?? 0,
                );
                return { paneId, index };
            }
            if (bounds.width && bounds.height) {
                const direction = edgeAt(bounds, x, y);
                if (direction) {
                    marker = content;
                    marker.dataset.splitPreview = direction;
                    return { paneId, direction };
                }
            }
        }
        return null;
    }

    function withinSource(x: number, y: number) {
        return sourceRect && x >= sourceRect.left && x <= sourceRect.right && y >= sourceRect.top && y <= sourceRect.bottom;
    }

    function areSameElements(left: HTMLElement[], right: HTMLElement[]) {
        return left.length === right.length && left.every((element, index) => element === right[index]);
    }

    function applyExternalShifts(elements: HTMLElement[], shiftDistance: number) {
        if (externalShiftDistance === shiftDistance && areSameElements(externalShiftElements, elements)) {
            return;
        }

        clearExternalShifts();
        externalShiftElements = elements;
        externalShiftDistance = shiftDistance;

        for (const el of externalShiftElements) {
            el.style.transform = `translateX(${shiftDistance}px)`;
            el.style.transition = 'transform 200ms ease';
        }
    }

    function restoreDraggedSourceVisibility() {
        if (!draggedSourceEl) {
            return;
        }

        draggedSourceEl.style.visibility = draggedSourceVisibility;
        draggedSourceEl = null;
        draggedSourceVisibility = '';
    }

    function hideDraggedSource(el: HTMLElement) {
        if (draggedSourceEl === el) {
            return;
        }

        restoreDraggedSourceVisibility();
        draggedSourceEl = el;
        draggedSourceVisibility = el.style.visibility;
        el.style.visibility = 'hidden';
    }

    function createDragPreview(el: HTMLElement) {
        const rect = el.getBoundingClientRect();
        const preview = el.cloneNode(true) as HTMLElement;
        preview.removeAttribute('data-tab-id');
        preview.setAttribute('data-tab-drag-preview', 'true');
        preview.setAttribute('aria-hidden', 'true');
        preview.style.position = 'fixed';
        preview.style.left = `${rect.left}px`;
        preview.style.top = `${rect.top}px`;
        preview.style.width = `${rect.width}px`;
        preview.style.height = `${rect.height}px`;
        preview.style.margin = '0';
        preview.style.pointerEvents = 'none';
        preview.style.transition = 'none';
        preview.style.zIndex = DRAG_PREVIEW_Z_INDEX;
        preview.style.boxSizing = 'border-box';
        preview.style.setProperty('-webkit-app-region', 'no-drag');
        document.body.append(preview);
        dragPreviewEl = preview;
    }

    function updateDragPreview(deltaX: number, deltaY: number) {
        const draggedEl = tabElements[dragIndex.value];
        if (!draggedEl) {
            return false;
        }

        if (!dragPreviewEl) {
            createDragPreview(draggedEl);
            hideDraggedSource(draggedEl);
        }

        if (!dragPreviewEl) {
            return false;
        }

        dragPreviewEl.style.transform = `translate3d(${deltaX}px, ${deltaY}px, 0)`;
        return true;
    }

    function clearDragPreview() {
        dragPreviewEl?.remove();
        dragPreviewEl = null;
        restoreDraggedSourceVisibility();
    }

    function onPointerMove(e: PointerEvent) {
        const deltaX = e.clientX - pointerStartX;
        const deltaY = e.clientY - pointerStartY;

        if (!isDragging.value) {
            if (Math.hypot(deltaX, deltaY) < THRESHOLD) {
                return;
            }
            isDragging.value = true;
            onDragStart?.(dragIndex.value);
            document.body.style.cursor = 'grabbing';
        }

        const draggedEl = tabElements[dragIndex.value];
        if (draggedEl && !updateDragPreview(deltaX, deltaY)) {
            draggedEl.style.transform = `translateX(${deltaX}px)`;
        }

        if (!withinSource(e.clientX, e.clientY)) {
            if (targetIndex !== dragIndex.value) {
                clearAllTransforms();
            }
            const target = targetAt(e.clientX, e.clientY);
            if (target?.index === undefined) {
                clearExternalShifts();
            }
            targetIndex = dragIndex.value;
            return;
        }
        clearMarker();
        clearExternalShifts();
        const newTarget = calcTargetIndex(deltaX);
        if (newTarget !== targetIndex) {
            targetIndex = newTarget;
            applyShifts();
        }
    }

    function clearAllTransforms() {
        for (const el of tabElements) {
            el.style.transform = '';
            el.style.transition = '';
        }
        clearExternalShifts();
    }

    function detachListeners() {
        activePointerTarget.value = null;
    }

    function resetDragState() {
        clearAllTransforms();
        clearDragPreview();
        isDragging.value = false;
        dragIndex.value = -1;
        targetIndex = -1;
        document.body.style.cursor = '';
        tabElements = [];
        slots = [];
        clearMarker();
        sourceRect = null;
        tabListSnapshots = [];
        detachListeners();
    }

    function finishDrag(event?: PointerEvent) {
        const from = dragIndex.value;
        const to = targetIndex;
        const tabId = tabElements[from]?.dataset.tabId;
        const dragging = isDragging.value;
        const reorder = dragging && event && withinSource(event.clientX, event.clientY);
        const drop = dragging && event && !reorder ? targetAt(event.clientX, event.clientY) : null;
        if (dragging) {
            lastDragEndTime = Date.now();
        }
        resetDragState();
        if (drop && tabId) {
            onDrop?.(tabId, drop);
        } else if (reorder && from !== to) {
            onReorder(from, to);
        }
    }

    function onPointerDown(e: PointerEvent, index: number) {
        if (e.button !== 0 || e.pointerType === 'touch') {
            return;
        }

        const el = getEventCurrentTarget(e, HTMLElement);
        if (!el) {
            return;
        }
        el.setPointerCapture(e.pointerId);

        pointerStartX = e.clientX;
        pointerStartY = e.clientY;
        dragIndex.value = index;
        targetIndex = index;

        captureSlots();

        activePointerTarget.value = el;
    }

    useEventListener(activePointerTarget, 'pointermove', onPointerMove);
    useEventListener(activePointerTarget, 'pointerup', (event: PointerEvent) => finishDrag(event));
    useEventListener(activePointerTarget, 'lostpointercapture', () => finishDrag());
    useEventListener(activePointerTarget, 'pointercancel', () => finishDrag());
    useEventListener(
        () => activePointerTarget.value?.ownerDocument,
        'keydown',
        (event: KeyboardEvent) => {
            if (event.key === 'Escape' && isDragging.value) {
                event.preventDefault();
                finishDrag();
            }
        },
    );

    function shouldSuppressClick() {
        return Date.now() - lastDragEndTime < CLICK_SUPPRESS_MS;
    }

    onScopeDispose(() => {
        if (activePointerTarget.value) {
            resetDragState();
        }
    });

    return {
        isDragging: readonly(isDragging),
        dragIndex: readonly(dragIndex),
        onPointerDown,
        shouldSuppressClick,
    };
};
