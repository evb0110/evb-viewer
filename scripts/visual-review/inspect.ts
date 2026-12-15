/** Run in the renderer. These are review hints, never assertions of a defect. */
export function inspectLayout() {
    const hints: string[] = [];
    const root = document.documentElement;
    if (root.scrollWidth > root.clientWidth + 1) {
        hints.push(`Page extends ${root.scrollWidth - root.clientWidth}px beyond the viewport`);
    }
    // A region that scrolls vertically inside another one that does too
    // traps the wheel: the inner box swallows it until its own end.
    // (No named helpers: the evaluated source must not reference bundler shims.)
    const scrollers = [...document.body.querySelectorAll('*')].filter(
        (element) =>
            element.scrollHeight > element.clientHeight + 1 &&
            ['auto', 'scroll'].includes(getComputedStyle(element).overflowY) &&
            element.checkVisibility(),
    );
    const scrolling = document.scrollingElement;
    if (scrolling && scrolling.scrollHeight > scrolling.clientHeight + 1) {
        scrollers.push(scrolling);
    }
    for (const element of scrollers) {
        const outer = scrollers.find((candidate) => candidate !== element && candidate.contains(element));
        if (outer) {
            const [inner, host] = [element, outer].map((node) =>
                [node.tagName.toLowerCase(), ...[...node.classList].slice(0, 2)].join('.'),
            );
            hints.push(`Nested vertical scroll: ${inner} inside ${host}`);
        }
    }
    for (const element of document.querySelectorAll<HTMLElement>(
        'dialog,[role=dialog],[role=menu],button,[role=tab],[role=menuitem],label,input:placeholder-shown',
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
        const text = element instanceof HTMLInputElement ? element.placeholder : element.innerText;
        const label = (element.getAttribute('aria-label') || text || element.tagName).replace(/\s+/gu, ' ').trim().slice(0, 80);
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
        if (style.textOverflow === 'ellipsis') {
            continue;
        }
        // Placeholders don't contribute to scrollWidth, even when cut mid-word.
        if (element instanceof HTMLInputElement) {
            const context = document.createElement('canvas').getContext('2d');
            const font = getComputedStyle(element, '::placeholder').font;
            if (context && font) {
                context.font = font;
                const available = element.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
                const overflow = context.measureText(element.placeholder).width - available;
                if (overflow > 1) {
                    hints.push(`Placeholder clipping (${Math.round(overflow)}px): ${location}`);
                }
            }
            continue;
        }
        if (!text.trim()) {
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
