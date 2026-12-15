/** Run in the renderer. These are review hints, never assertions of a defect. */
export function inspectLayout() {
    const hints: string[] = [];
    const root = document.documentElement;
    if (root.scrollWidth > root.clientWidth + 1) {
        hints.push(`Page extends ${root.scrollWidth - root.clientWidth}px beyond the viewport`);
    }
    for (const element of document.querySelectorAll<HTMLElement>(
        'dialog,[role=dialog],[role=menu],button,[role=tab],[role=menuitem],label',
    )) {
        const rect = element.getBoundingClientRect();
        if (
            !rect.width ||
            !rect.height ||
            rect.right <= 0 ||
            rect.bottom <= 0 ||
            rect.left >= innerWidth ||
            rect.top >= innerHeight ||
            !element.checkVisibility({ visibilityProperty: true, opacityProperty: true })
        ) {
            continue;
        }
        const label = (element.getAttribute('aria-label') || element.innerText || element.tagName)
            .replace(/\s+/gu, ' ')
            .trim()
            .slice(0, 80);
        const location = `"${label}" at (${Math.round(rect.left)}, ${Math.round(rect.top)})`;
        if (
            element.matches('dialog,[role=dialog],[role=menu]') &&
            (rect.left < -1 || rect.top < -1 || rect.right > innerWidth + 1 || rect.bottom > innerHeight + 1)
        ) {
            hints.push(`Surface outside viewport: ${location}`);
        }
        // Ellipses and scroll containers are intentional. Only flag content
        // cut off by the control itself, not the viewer's scrollable pages.
        const style = getComputedStyle(element);
        if (!element.innerText.trim() || style.textOverflow === 'ellipsis') {
            continue;
        }
        const x = element.scrollWidth - element.clientWidth;
        const y = element.scrollHeight - element.clientHeight;
        if (x > 1 && ['hidden', 'clip'].includes(style.overflowX)) {
            hints.push(`Horizontal clipping (${x}px): ${location}`);
        }
        if (y > 1 && ['hidden', 'clip'].includes(style.overflowY)) {
            hints.push(`Vertical clipping (${y}px): ${location}`);
        }
    }
    return hints;
}
