import type { IPdfViewportWritePort } from '@app/modules/pdf-viewer/runtime/viewport/pdfViewportWritePort';

export const usePdfDrag = (dragModeEnabled: () => boolean, viewportWritePort: IPdfViewportWritePort) => {
    const isDragging = ref(false);
    let dragStartX = 0;
    let dragStartY = 0;

    function startDrag(e: MouseEvent, container: HTMLElement | null) {
        if (!dragModeEnabled() || !container) {
            return;
        }
        isDragging.value = true;
        dragStartX = e.clientX;
        dragStartY = e.clientY;
        e.preventDefault();
    }

    function onDrag(e: MouseEvent, container: HTMLElement | null) {
        if (!dragModeEnabled() || !isDragging.value || !container) {
            return;
        }
        const dx = e.clientX - dragStartX;
        const dy = e.clientY - dragStartY;
        const intentId = `pan-drag:${String(e.timeStamp)}`;
        viewportWritePort.apply(container, {
            intent: viewportWritePort.beginIntent(intentId),
            reason: 'user-pan-drag',
            left: container.scrollLeft - dx,
            top: container.scrollTop - dy,
        });
        dragStartX = e.clientX;
        dragStartY = e.clientY;
    }

    function stopDrag() {
        isDragging.value = false;
    }

    return {
        isDragging,
        startDrag,
        onDrag,
        stopDrag,
    };
};
