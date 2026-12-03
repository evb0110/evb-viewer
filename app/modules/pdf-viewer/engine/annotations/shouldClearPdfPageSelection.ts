const NAVIGABLE_NATIVE_LINK_SELECTOR = '.linkAnnotation a[href], .linkAnnotation a[role="link"]';

export function shouldClearPdfPageSelection(target: EventTarget | null) {
    if (!(target instanceof Element)) {
        return true;
    }
    if (target.closest('.pdf-annotation-editor-layer')) {
        return false;
    }
    if (target.closest(NAVIGABLE_NATIVE_LINK_SELECTOR)) {
        return true;
    }
    return !target.closest('[data-annotation-id]');
}
