import type { VNode } from 'vue';
import type { IAppButtonProps, TControlColor } from '@app/types/controls';

/** A button a toast offers; clicking it does not dismiss the toast by itself. */
export interface IAppToastAction extends IAppButtonProps {
    onClick?: (event: MouseEvent) => void;
    onMousedown?: (event: MouseEvent) => void;
}

export interface IAppToast {
    id: string | number;
    title?: string | undefined;
    description?: string | (() => VNode) | undefined;
    icon?: string | undefined;
    color?: TControlColor | undefined;
    actions?: readonly IAppToastAction[] | undefined;
    /** Milliseconds before it closes; `Infinity` keeps it until dismissed. */
    duration?: number | undefined;
    /** Shows the remaining time as a bar along the bottom edge. */
    progress?: boolean | undefined;
    /** Shows the Close button; false makes the toast answerable only through its actions. */
    close?: boolean | undefined;
    open?: boolean | undefined;
    class?: string | undefined;
    'onUpdate:open'?: ((open: boolean) => void) | undefined;
    /** Times the same toast was raised again while showing; the toast pulses on each. */
    duplicateCount?: number | undefined;
    updating?: boolean | undefined;
}

export type TAppToastInput = Omit<IAppToast, 'id' | 'duplicateCount' | 'updating'> & { id?: string | number | undefined };

/** At most three toasts stack in the corner; an older one yields to a newer one. */
export const TOAST_STACK_LIMIT = 3;
const TOAST_CLOSE_ANIMATION_MS = 200;

function createToastId() {
    return `${Date.now()}-${Math.random().toString(36).slice(2, 9)}`;
}

/**
 * The app's toast stack. One owner, one list: `AppToaster` renders it and
 * every caller adds, updates or removes entries by id. Adding a toast whose id
 * is showing updates it in place and pulses it instead of stacking a copy.
 */
export function useToast() {
    const toasts = useState<IAppToast[]>('toasts', () => []);

    function mergeDuplicate(index: number, toast: IAppToast) {
        const current = toasts.value[index];
        if (!current) {
            return;
        }
        toasts.value[index] = { ...current, ...toast, duplicateCount: (current.duplicateCount ?? 0) + 1 };
    }

    function add(input: TAppToastInput): IAppToast {
        const toast: IAppToast = { ...input, id: input.id ?? createToastId(), open: true };
        const existingIndex = toasts.value.findIndex((entry) => entry.id === toast.id);
        if (existingIndex !== -1) {
            mergeDuplicate(existingIndex, toast);
            return toast;
        }
        toasts.value = [...toasts.value, toast].slice(-TOAST_STACK_LIMIT);
        return toast;
    }

    function update(id: string | number, patch: Partial<TAppToastInput>) {
        const index = toasts.value.findIndex((entry) => entry.id === id);
        const current = toasts.value[index];
        if (!current) {
            return;
        }
        toasts.value[index] = { ...current, ...patch, id, duration: patch.duration, open: true, updating: true };
        void nextTick(() => {
            const settled = toasts.value.findIndex((entry) => entry.id === id);
            const entry = toasts.value[settled];
            if (entry?.updating) {
                toasts.value[settled] = { ...entry, updating: undefined };
            }
        });
    }

    function remove(id: string | number) {
        const index = toasts.value.findIndex((entry) => entry.id === id);
        const current = toasts.value[index];
        // An update in the same tick restarted this toast; its close must not win.
        if (current?.updating) {
            return;
        }
        if (current) {
            toasts.value[index] = { ...current, open: false };
        }
        setTimeout(() => {
            toasts.value = toasts.value.filter((entry) => entry.id !== id);
        }, TOAST_CLOSE_ANIMATION_MS);
    }

    function clear() {
        toasts.value = [];
    }

    return { toasts, add, update, remove, clear };
}
