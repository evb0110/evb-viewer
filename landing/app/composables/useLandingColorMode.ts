import { useColorMode, useMounted } from '@vueuse/core';

/** Kept from the site's earlier color-mode module so saved choices carry over. */
export const LANDING_THEME_COOKIE = 'nuxt-color-mode';
const LANDING_THEME_COOKIE_MAX_AGE = 60 * 60 * 24 * 180;

type TLandingThemePreference = 'light' | 'dark' | 'system';

/**
 * Paints the saved theme before first paint: an explicit choice from the
 * cookie, otherwise the system preference. The server renders an explicit
 * choice into `<html class>` itself; this covers the system case.
 */
export const LANDING_THEME_BOOT_SCRIPT =
    `(()=>{var c=document.cookie.match(/(?:^|;\\s*)${LANDING_THEME_COOKIE}=(light|dark)(?:;|$)/);` +
    "var t=c?c[1]:(window.matchMedia('(prefers-color-scheme: dark)').matches?'dark':'light');" +
    "var l=document.documentElement.classList;l.toggle('dark',t==='dark');l.toggle('light',t!=='dark')})()";

/**
 * The site's light/dark theme. The cookie holds an explicit choice and the
 * server renders it, so a reader who chose a theme never sees the other one
 * flash; without a choice the theme follows the system. VueUse owns the
 * `<html>` class once the page is interactive.
 */
export function useLandingColorMode() {
    const cookie = useCookie<string | null>(LANDING_THEME_COOKIE, {
        default: () => null,
        maxAge: LANDING_THEME_COOKIE_MAX_AGE,
        path: '/',
        sameSite: 'lax',
        secure: !import.meta.dev,
    });
    const preference = computed<TLandingThemePreference>(() =>
        cookie.value === 'light' || cookie.value === 'dark' ? cookie.value : 'system',
    );
    const store = computed<'light' | 'dark' | 'auto'>({
        get: () => (preference.value === 'system' ? 'auto' : preference.value),
        set: (value) => {
            cookie.value = value === 'auto' ? null : value;
        },
    });
    const mode = useColorMode({ storageRef: store, selector: 'html', attribute: 'class', disableTransition: true });
    const isMounted = useMounted();

    useHead(() => (preference.value === 'system' ? {} : { htmlAttrs: { class: preference.value } }));

    /** The theme in effect: the system's is known only once the page runs. */
    const value = computed<'light' | 'dark' | 'unknown'>(() => {
        if (preference.value !== 'system') {
            return preference.value;
        }
        if (!isMounted.value) {
            return 'unknown';
        }
        return mode.state.value === 'dark' ? 'dark' : 'light';
    });

    function setPreference(theme: 'light' | 'dark') {
        mode.value = theme;
    }

    return { preference, value, setPreference };
}
