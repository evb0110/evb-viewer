import { parsePageNumber } from '@contracts/pageNumbers';
import type { TPageNumber } from '@contracts/pageNumbers';

/** Applies canonical placeholder styles resolved by the virtualization view model. */
export function applyPagePlaceholderStyles(
    containerRoot: HTMLElement,
    getPlaceholderStyle: (pageNumber: TPageNumber) => Record<string, string> | null,
) {
    const containers = containerRoot.querySelectorAll<HTMLDivElement>('.page_container');
    containers.forEach((container) => {
        const parsedPageNumber = Number.parseInt(container.dataset.page ?? '', 10);
        const pageNumber = parsePageNumber(parsedPageNumber);
        if (pageNumber === null) {
            return;
        }
        const style = getPlaceholderStyle(pageNumber);
        if (!style) {
            return;
        }
        for (const [property, value] of Object.entries(style)) {
            container.style.setProperty(property, value);
        }
    });
}
