import { watch } from 'vue';
import type { TAppTheme } from '@contracts/shared';

/**
 * Sets exactly one of `light` / `dark` on `<html>`, the class every theme
 * token keys on. The boot script in server/utils/staticDocumentHead.ts paints
 * the saved theme first; after that this is the only writer.
 */
export function applyDocumentTheme(theme: TAppTheme) {
    if (typeof document === 'undefined') {
        return;
    }
    const classes = document.documentElement.classList;
    const dark = theme === 'dark';
    classes.toggle('dark', dark);
    classes.toggle('light', !dark);
}

/** Keeps `<html>` on the theme the settings name, as they load and change. */
export function useDocumentTheme(theme: () => TAppTheme) {
    watch(theme, applyDocumentTheme, { immediate: true });
}
// ci-probe-app-2
