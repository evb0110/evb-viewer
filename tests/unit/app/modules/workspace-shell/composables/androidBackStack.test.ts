import { effectScope, ref } from 'vue';
import { describe, expect, it, vi } from 'vitest';
import { createBackStack } from '@app/modules/workspace-shell/composables/androidBackStack';

describe('system Back dismissal', () => {
    it('dismisses one active surface at a time and restores ordering when a surface reopens', () => {
        const stack = createBackStack();
        const back = () => {
            const event = new Event('evb:back', { cancelable: true });
            stack.handleBack(event);
            return event.defaultPrevented;
        };
        const scope = effectScope();
        const mode = ref(true);
        const sheet = ref(false);
        scope.run(() => {
            stack.register(mode, () => {
                mode.value = false;
            });
            stack.register(sheet, () => {
                sheet.value = false;
            });
        });
        sheet.value = true;
        expect(back()).toBe(true);
        expect(sheet.value).toBe(false);
        expect(mode.value).toBe(true);
        expect(back()).toBe(true);
        expect(back()).toBe(false);
        sheet.value = true;
        mode.value = true;
        expect(back()).toBe(true);
        expect(sheet.value).toBe(true);
        expect(mode.value).toBe(false);
        scope.stop();
        expect(back()).toBe(false);
    });

    it('does not consume uncommitted, handled, or detached Back events', () => {
        const stack = createBackStack();
        const close = vi.fn();
        const release = stack.register(true, close);
        stack.handleBack(new Event('evb:back'));
        const consumed = new Event('evb:back', { cancelable: true });
        consumed.preventDefault();
        stack.handleBack(consumed);
        release();
        stack.handleBack(new Event('evb:back', { cancelable: true }));
        expect(close).not.toHaveBeenCalled();
    });
});
