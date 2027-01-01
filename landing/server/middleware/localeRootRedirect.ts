import { DEFAULT_LOCALE } from '@i18n-core';
import { LOCALE_COOKIE_MAX_AGE_SECONDS, LOCALE_COOKIE_NAME, localizeLandingPath, rootLocale } from '~~/shared/localeRoutes';

// Only the bare root is language-neutral: it sends visitors to their
// remembered language, else to their browser's, keeping the query string.
// Every other path already names its locale and renders as requested.
export default defineEventHandler((event) => {
    const url = getRequestURL(event);
    if (url.pathname !== '/') {
        return;
    }
    const locale = rootLocale(getCookie(event, LOCALE_COOKIE_NAME), getRequestHeader(event, 'accept-language'));
    if (locale === DEFAULT_LOCALE) {
        return;
    }
    setCookie(event, LOCALE_COOKIE_NAME, locale, {
        path: '/',
        maxAge: LOCALE_COOKIE_MAX_AGE_SECONDS,
        sameSite: 'lax',
        secure: !import.meta.dev,
    });
    setResponseHeader(event, 'cache-control', 'private, no-store');
    return sendRedirect(event, `${localizeLandingPath('/', locale)}${url.search}`, 302);
});
