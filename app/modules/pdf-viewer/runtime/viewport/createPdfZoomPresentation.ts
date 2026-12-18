import { pdfViewerDomSelectors } from '@app/modules/pdf-viewer/dom/pdfViewerDom';

// Bound the time a discrete zoom may appear unanswered. Continuous
// input hands control back to the viewport immediately, even on a slow page.
const MAX_HOLD_MS = 100;

function intersects(box: DOMRect, clip: DOMRect) {
    return box.right > clip.left && box.left < clip.right && box.bottom > clip.top && box.top < clip.bottom;
}

/**
 * Keep the last reading frame in place for a discrete zoom. Layout
 * and native scrolling already have their final geometry. Project only
 * the page contents, including text and annotations, back to the old boxes.
 */
export function createPdfZoomPresentation() {
    let pending: ReturnType<typeof start> | undefined;

    function clear() {
        if (pending) {
            pending.deadline.removeEventListener('abort', clear);
            for (const { content, regions } of pending.frames) {
                content.style.transform = '';
                for (const canvas of regions) {
                    canvas.style.visibility = '';
                }
            }
            pending = undefined;
        }
    }

    function start(viewer: HTMLElement) {
        const clip = viewer.getBoundingClientRect();
        const frames = Array.from(viewer.querySelectorAll<HTMLElement>(pdfViewerDomSelectors.pageContainer)).flatMap((box) => {
            if (!box.dataset.pageRaster || box.classList.contains('page_container--buffered')) {
                return [];
            }
            const before = box.getBoundingClientRect();
            const content = box.querySelector<HTMLElement>('.page_presentation');
            if (!content || !intersects(before, clip)) {
                return [];
            }
            // A reduction can expose more of a large sheet than its sharp window
            // covers. Keep just the currently presented canvases in the old frame.
            const detail = content.querySelector<HTMLElement>('.page_canvas__detail-layer');
            const regions = detail && detail.style.visibility !== 'hidden' ? Array.from(detail.querySelectorAll('canvas')) : [];
            return [{ box, content, before, regions, page: Number(box.dataset.page) }];
        });
        if (!frames.length) {
            return;
        }
        // Only the visual hold expires. The paint and its validity are
        // governed by the rendering session, regardless of its duration.
        const deadline = AbortSignal.timeout(MAX_HOLD_MS);
        deadline.addEventListener('abort', clear, { once: true });
        return { frames, clip, waiting: new Set<number>(), deadline };
    }

    return {
        clear,
        get pending() {
            return !!pending;
        },
        capture(viewer: HTMLElement | null) {
            if (!viewer) {
                clear();
                return;
            }
            // Further clicks retarget the same frame without extending its deadline.
            const current = (pending ??= start(viewer));
            if (!current) {
                return;
            }
            current.waiting = new Set(current.frames.map(({ page }) => page));
            return (placed: boolean) => {
                if (pending !== current) {
                    return;
                }
                const positions = current.frames.map((frame) => ({ ...frame, after: frame.box.getBoundingClientRect() }));
                for (const { page, before, after, regions } of positions) {
                    if (
                        after.width === before.width ||
                        (after.width < before.width && !regions.length) ||
                        !intersects(after, current.clip)
                    ) {
                        current.waiting.delete(page);
                    }
                }
                if (!placed || !current.waiting.size || positions.some(({ after }) => !after.width || !after.height)) {
                    clear();
                    return;
                }
                for (const { before, after, content, regions } of positions) {
                    for (const canvas of regions) {
                        canvas.style.visibility = 'visible';
                    }
                    content.style.transform = `translate(${before.left - after.left}px, ${before.top - after.top}px) scale(${before.width / after.width}, ${before.height / after.height})`;
                }
            };
        },
        painted(page: number) {
            if (pending?.waiting.delete(page) && !pending.waiting.size) {
                clear();
            }
        },
    };
}
