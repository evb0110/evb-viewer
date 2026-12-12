import { requirePageNumber } from '@contracts/pageNumbers';
import type { Ref } from 'vue';
import { clamp01 } from '@app/modules/pdf-viewer/engine/annotation-geometry/annotationGeometryPrimitives';

interface IPagePointTarget {
    pageContainer: HTMLElement;
    pageNumber: number;
    pageX: number;
    pageY: number;
}

interface IPdfPagePointResolverOptions {
    viewerContainer: Ref<HTMLElement | null>;
    currentPage: Ref<number>;
}

function squaredDistanceToRect(clientX: number, clientY: number, rect: DOMRect) {
    const dx = clientX < rect.left ? rect.left - clientX : clientX > rect.right ? clientX - rect.right : 0;
    const dy = clientY < rect.top ? rect.top - clientY : clientY > rect.bottom ? clientY - rect.bottom : 0;
    return dx * dx + dy * dy;
}

function findPageContainerAtPoint(container: HTMLElement, clientX: number, clientY: number): HTMLElement | null {
    if (typeof document !== 'undefined') {
        const pointElement = document.elementFromPoint(clientX, clientY);
        if (pointElement instanceof HTMLElement) {
            const pageContainer = pointElement.closest<HTMLElement>('.page_container');
            if (pageContainer && container.contains(pageContainer)) {
                return pageContainer;
            }
        }
    }

    let nearest: HTMLElement | null = null;
    let nearestDistanceSquared = Number.POSITIVE_INFINITY;
    for (const element of container.querySelectorAll<HTMLElement>('.page_container')) {
        const rect = element.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) {
            continue;
        }
        if (clientX >= rect.left && clientX <= rect.right && clientY >= rect.top && clientY <= rect.bottom) {
            return element;
        }
        const distanceSquared = squaredDistanceToRect(clientX, clientY, rect);
        if (distanceSquared < nearestDistanceSquared) {
            nearest = element;
            nearestDistanceSquared = distanceSquared;
        }
    }

    return nearest;
}

export function createPdfPagePointResolver(options: IPdfPagePointResolverOptions) {
    const { viewerContainer, currentPage } = options;

    function resolvePagePointTarget(clientX: number, clientY: number): IPagePointTarget | null {
        const container = viewerContainer.value;
        if (!container) {
            return null;
        }
        const pageContainer = findPageContainerAtPoint(container, clientX, clientY);
        if (!pageContainer) {
            return null;
        }
        const rect = pageContainer.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) {
            return null;
        }
        const parsedPageNumber = pageContainer.dataset.page ? Number(pageContainer.dataset.page) : requirePageNumber(currentPage.value);
        if (!Number.isFinite(parsedPageNumber) || parsedPageNumber <= 0) {
            return null;
        }
        return {
            pageContainer,
            pageNumber: parsedPageNumber,
            pageX: clamp01((clientX - rect.left) / rect.width),
            pageY: clamp01((clientY - rect.top) / rect.height),
        };
    }

    return {
        resolvePagePointTarget,
    };
}
