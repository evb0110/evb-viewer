import { inject, provide, toValue, watch, type InjectionKey, type MaybeRefOrGetter } from 'vue';
import { defaultWindow, useEventListener } from '@vueuse/core';

const ANDROID_BACK_EVENT_NAME = 'evb:back';

export function createBackStack() {
    const entries = new Set<{ dismiss: () => void }>();

    function register(active: MaybeRefOrGetter<boolean>, dismiss: () => void) {
        return watch(
            () => toValue(active),
            (open, _, onCleanup) => {
                if (!open) {
                    return;
                }
                const entry = { dismiss };
                entries.add(entry);
                onCleanup(() => entries.delete(entry));
            },
            { immediate: true, flush: 'sync' },
        );
    }

    // A committed system Back cancels one transient surface. Never mutate
    // router history or synthesize an Escape that could reach several owners.
    function handleBack(event: Event) {
        if (event.defaultPrevented || !event.cancelable) {
            return;
        }
        const top = Array.from(entries).at(-1);
        if (top) {
            event.preventDefault();
            top.dismiss();
        }
    }

    return { register, handleBack };
}

const backStackKey: InjectionKey<ReturnType<typeof createBackStack>> = Symbol('back-stack');

export function provideBackStack(active: () => boolean) {
    const stack = createBackStack();
    provide(backStackKey, stack);
    useEventListener(defaultWindow, ANDROID_BACK_EVENT_NAME, (event: Event) => {
        if (active()) {
            stack.handleBack(event);
        }
    });
    return stack;
}

export function useBackDismissal(active: MaybeRefOrGetter<boolean>, dismiss: () => void) {
    inject(backStackKey, null)?.register(active, dismiss);
}
