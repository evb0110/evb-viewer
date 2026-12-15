import { useResizeObserver } from '@vueuse/core';

/**
 * Publishes the host's text zoom as `--app-text-zoom` on the document element.
 *
 * Android applies the system font size as WebView text zoom: font sizes grow,
 * while rem and pixel lengths keep their size. Fixed-size icons then shrink
 * beside text that doubled. The factor is the resolved root font size over the
 * laid-out width of one rem; it is 1 wherever text and lengths scale together.
 * A text probe resizes with the zoom, so a live change in Android settings is
 * picked up without a reload.
 */
export function useTextZoom() {
    const probe = shallowRef<HTMLElement | null>(null);
    const probeText = shallowRef<HTMLElement | null>(null);

    function measure() {
        const element = probe.value;
        if (!element) {
            return;
        }
        const remWidth = element.getBoundingClientRect().width;
        const fontSize = Number.parseFloat(getComputedStyle(document.documentElement).fontSize);
        const zoom = remWidth > 0 && Number.isFinite(fontSize) ? fontSize / remWidth : 1;
        document.documentElement.style.setProperty('--app-text-zoom', String(Math.round(Math.max(zoom, 1) * 100) / 100));
    }

    onMounted(() => {
        const element = document.createElement('span');
        element.setAttribute('aria-hidden', 'true');
        // One rem wide; the text inside grows with the zoom and drives the observer.
        element.style.cssText =
            'position:fixed;inset-block-start:-100vh;inset-inline-start:0;inline-size:1rem;visibility:hidden;pointer-events:none;white-space:nowrap;font-size:1rem';
        const text = document.createElement('span');
        text.textContent = 'MM';
        element.append(text);
        document.body.append(element);
        probe.value = element;
        probeText.value = text;
        measure();
    });
    useResizeObserver(probeText, () => measure());
    onScopeDispose(() => {
        probe.value?.remove();
        probe.value = null;
        probeText.value = null;
        document.documentElement.style.removeProperty('--app-text-zoom');
    });
}
