import { DEFAULT_LOCALE } from '../packages/i18n-core/localeCodes';
import { LOCALE_COOKIE_MAX_AGE_SECONDS, LOCALE_COOKIE_NAME, localizeLandingPath, rootLocale } from './shared/localeRoutes';

// The Vercel route runs only on /. All localized pages are ordinary static files.
export default function middleware(request: Request) {
    const prefix = LOCALE_COOKIE_NAME + '=';
    const cookie = request.headers
        .get('cookie')
        ?.split(/; */u)
        .find((part) => part.startsWith(prefix));
    const locale = rootLocale(cookie?.slice(prefix.length), request.headers.get('accept-language'));
    if (locale === DEFAULT_LOCALE) {
        return new Response(null, { headers: { 'x-middleware-next': '1' } });
    }
    const target = new URL(request.url);
    target.pathname = localizeLandingPath('/', locale);
    return new Response(null, {
        status: 302,
        headers: {
            location: target.href,
            'cache-control': 'private, no-store',
            'set-cookie': `${prefix}${locale}; Max-Age=${LOCALE_COOKIE_MAX_AGE_SECONDS}; Path=/; SameSite=Lax; Secure`,
        },
    });
}
