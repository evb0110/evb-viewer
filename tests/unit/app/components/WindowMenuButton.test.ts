// @vitest-environment happy-dom
import { createApp, h, nextTick } from 'vue';
import { expect, it, vi } from 'vitest';
import WindowMenuButton from '@app/modules/workspace-shell/components/WindowMenuButton.vue';

const showMenu = vi.hoisted(() => vi.fn(async () => true));
vi.mock('@app/utils/getHostCapability', () => ({ getHostCapability: () => ({ showApplicationMenu: showMenu }) }));

it('opens the application menu by click or lone Alt, leaving Alt shortcuts and pointer gestures alone', async () => {
    vi.stubGlobal('useTypedI18n', () => ({ t: () => 'Menu' }));
    const host = document.createElement('div');
    const app = createApp(WindowMenuButton);
    app.component('AppIcon', () => h('span'));
    app.mount(host);
    const altDown = () => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Alt', altKey: true }));
    const altUp = () => window.dispatchEvent(new KeyboardEvent('keyup', { key: 'Alt' }));
    try {
        await nextTick();
        host.querySelector('button')!.click();
        expect(showMenu).toHaveBeenCalledTimes(1);
        altDown();
        altUp();
        expect(showMenu).toHaveBeenCalledTimes(2);
        altDown();
        window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', altKey: true }));
        altUp();
        altDown();
        window.dispatchEvent(new PointerEvent('pointerdown', { altKey: true }));
        altUp();
        expect(showMenu).toHaveBeenCalledTimes(2);
    } finally {
        app.unmount();
        vi.unstubAllGlobals();
    }
    altDown();
    altUp();
    expect(showMenu).toHaveBeenCalledTimes(2);
});
