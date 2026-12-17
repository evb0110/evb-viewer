import { DEFAULT_LOCALE } from '@i18n-core';
import {
    LOCALE_COOKIE_MAX_AGE_SECONDS,
    LOCALE_COOKIE_NAME,
    isLandingLocale,
    localizeLandingPath,
    matchAcceptLanguage,
} from '~~/shared/localeRoutes';

// Only the bare root is language-neutral: it sends visitors to their
// remembered language, else to their browser's, keeping the query string.
// Every other path already names its locale and renders as requested.
export default defineEventHandler((event) => {
    const url = getRequestURL(event);
    if (url.pathname !== '/') {
        return;
    }
    const cookieLocale = getCookie(event, LOCALE_COOKIE_NAME);
    const locale = isLandingLocale(cookieLocale)
        ? cookieLocale
        : (matchAcceptLanguage(getRequestHeader(event, 'accept-language') ?? '') ?? DEFAULT_LOCALE);
    if (locale === DEFAULT_LOCALE) {
        return;
    }
    setCookie(event, LOCALE_COOKIE_NAME, locale, {
        path: '/',
        maxAge: LOCALE_COOKIE_MAX_AGE_SECONDS,
        sameSite: 'lax',
        secure: !import.meta.dev,
    });
    return sendRedirect(event, `${localizeLandingPath('/', locale)}${url.search}`, 302);
});
