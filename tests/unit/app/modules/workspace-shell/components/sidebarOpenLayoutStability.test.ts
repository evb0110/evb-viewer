// @vitest-environment happy-dom

import { createApp, defineComponent, h, nextTick, ref } from 'vue';
import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { SIDEBAR } from '@app/constants/pdfLayout';
import WorkspaceSidebarHost from '@app/modules/workspace-shell/components/layout/WorkspaceSidebarHost.vue';

function mountHost() {
    const host = document.createElement('div');
    document.body.append(host);
    const showSidebar = ref(false);
    const isOverlay = ref(false);
    const slideEvents: string[] = [];
    const app = createApp(
        defineComponent({
            setup: () => () =>
                h(
                    WorkspaceSidebarHost,
                    {
                        isResizingSidebar: false,
                        isOverlay: isOverlay.value,
                        resizeAriaLabel: 'Resize sidebar',
                        showSidebar: showSidebar.value,
                        sidebarContentWidth: SIDEBAR.DEFAULT_WIDTH,
                        sidebarMaxWidth: SIDEBAR.MAX_WIDTH,
                        sidebarWrapperStyle: { width: `${String(SIDEBAR.DEFAULT_WIDTH + SIDEBAR.RESIZER_WIDTH)}px` },
                        onSlideStart: () => slideEvents.push('start'),
                        onSlideEnd: () => slideEvents.push('end'),
                        onDismiss: () => {
                            showSidebar.value = false;
                        },
                    },
                    { sidebar: () => h('div', { class: 'panel' }) },
                ),
        }),
    );
    app.component('AppButton', { setup: () => () => h('button') });
    app.mount(host);
    return {
        dispose() {
            app.unmount();
            host.remove();
        },
        content: () => host.querySelector<HTMLElement>('.sidebar-wrapper__content'),
        host,
        isOverlay,
        showSidebar,
        slideEvents,
        wrapper: () => host.querySelector<HTMLElement>('.sidebar-wrapper'),
    };
}

// happy-dom does not apply the component stylesheet, so the wrapper reports the
// transform slide the production CSS declares through a stubbed computed style.
function stubWrapperTransformSlide(wrapper: HTMLElement | null, durationMs: number) {
    const original = window.getComputedStyle.bind(window);
    const spy = vi.spyOn(window, 'getComputedStyle').mockImplementation((element, pseudo) => {
        const style = original(element, pseudo);
        if (element !== wrapper) {
            return style;
        }
        // Own data properties shadow happy-dom's prototype setters, which
        // reject writes from an object they did not construct.
        return Object.defineProperties(Object.create(style) as CSSStyleDeclaration, {
            transitionProperty: { value: 'transform' },
            transitionDuration: { value: `${String(durationMs)}ms` },
            transitionDelay: { value: '0s' },
        });
    });
    return () => spy.mockRestore();
}

function dispatchTransitionEnd(target: HTMLElement, propertyName: string) {
    const event = new Event('transitionend', { bubbles: true });
    Object.defineProperty(event, 'propertyName', { value: propertyName });
    target.dispatchEvent(event);
}

describe('sidebar open layout stability', () => {
    it('reports the slide from the toggle until the wrapper finishes its compositor transform transition', async () => {
        const view = mountHost();
        onTestFinished(view.dispose);
        await nextTick();
        onTestFinished(stubWrapperTransformSlide(view.wrapper(), 200));

        view.showSidebar.value = true;
        await nextTick();
        expect(view.slideEvents).toEqual(['start']);
        expect(view.wrapper()?.style.getPropertyValue('--sidebar-slide-width')).toBe(
            `${String(SIDEBAR.DEFAULT_WIDTH + SIDEBAR.RESIZER_WIDTH)}px`,
        );
        expect(view.content()?.style.width).toBe(`${String(SIDEBAR.DEFAULT_WIDTH)}px`);

        // A child's bubbled transitionend must not release the viewer while the wrapper is still sliding.
        dispatchTransitionEnd(view.content() as HTMLElement, 'transform');
        expect(view.slideEvents).toEqual(['start']);

        dispatchTransitionEnd(view.wrapper() as HTMLElement, 'transform');
        expect(view.slideEvents).toEqual(['start', 'end']);

        // Closing keeps the panel at its open width through the slide and collapses it once settled.
        view.showSidebar.value = false;
        await nextTick();
        expect(view.slideEvents).toEqual(['start', 'end', 'start']);
        expect(view.content()?.style.width).toBe(`${String(SIDEBAR.DEFAULT_WIDTH)}px`);

        dispatchTransitionEnd(view.wrapper() as HTMLElement, 'transform');
        await nextTick();
        expect(view.slideEvents).toEqual(['start', 'end', 'start', 'end']);
        expect(view.content()?.style.width).toBe('');
    });

    it('offers a close button inside the overlay even when the neighboring scrim is covered', async () => {
        const view = mountHost();
        onTestFinished(view.dispose);
        view.isOverlay.value = true;
        view.showSidebar.value = true;
        await nextTick();

        expect(view.host.querySelector('.workspace-main.is-overlay')).not.toBeNull();
        expect(view.wrapper()?.querySelector('[role="separator"]')).toBeNull();
        const close = view.wrapper()?.querySelector<HTMLButtonElement>('button[aria-label="common.close"]');
        expect(close).not.toBeNull();
        close?.click();
        await nextTick();

        expect(view.wrapper()?.inert).toBe(true);
        expect(view.host.querySelector('.sidebar-scrim')).toBeNull();
    });
});
