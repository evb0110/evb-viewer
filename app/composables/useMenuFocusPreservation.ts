import { watch, type WatchStopHandle } from 'vue';

/**
 * An open menu whose focused entry becomes disabled, as when another document
 * becomes active, loses focus to the page. Focus then moves to the menu panel,
 * so arrow keys and typeahead keep working.
 */
export function useMenuFocusPreservation(isOpen: () => boolean, items: () => unknown, panelSelector: string): WatchStopHandle {
    return watch(
        items,
        () => {
            if (!isOpen()) {
                return;
            }
            // A submenu opens its own panel of the same kind, portalled apart from the root.
            const panels = [...document.querySelectorAll<HTMLElement>(panelSelector)];
            const focused = document.activeElement;
            // Focus is still on an entry of this menu that just became disabled, or lost already.
            const owner =
                focused instanceof HTMLElement && focused.matches(':disabled')
                    ? panels.find((panel) => panel.contains(focused))
                    : undefined;
            if (isOpen() && (owner || focused === document.body)) {
                (owner ?? panels.at(-1))?.focus();
            }
        },
        { flush: 'post' },
    );
}
