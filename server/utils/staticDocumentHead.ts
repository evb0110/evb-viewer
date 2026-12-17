import { LOCALE_CODES, PRIVACY_MESSAGES } from '@i18n-core';
import enMessages from '@i18n-app/messages/en';
import { DEFAULT_SETTINGS } from '@contracts/settings';

const SEO_IMAGE_PATH = '/evb-viewer-seo.png';
const SEO_IMAGE_WIDTH = '1600';
const SEO_IMAGE_HEIGHT = '1038';
const BROWSER_SETTINGS_STORAGE_KEY = 'evb-viewer:browser:settings';
const FALLBACK_LANDING_URL = 'https://evb-viewer.com/';

const SESSION_STORAGE_SHIM_BODY =
    "try{void window.sessionStorage}catch{Object.defineProperty(window,'sessionStorage',{configurable:true,value:{getItem(){return null},setItem(){},removeItem(){}}})}";

// Paint the saved theme before Vue mounts: read the canonical localStorage
// settings (falling back to the legacy theme cookie during the one-release
// migration) and set the theme class `useDocumentTheme` then owns.
const THEME_CLASS_BODY =
    'var t;try{' +
    `var r=window.localStorage.getItem(${JSON.stringify(BROWSER_SETTINGS_STORAGE_KEY)});` +
    'if(r){var p=JSON.parse(r);' +
    `if(p&&typeof p==='object'&&(p.version===undefined||(typeof p.version==='number'&&p.version>=1&&p.version<=${String(DEFAULT_SETTINGS.version)}))&&(p.theme==='light'||p.theme==='dark'))t=p.theme}` +
    'if(!t){var m=document.cookie.match(/(?:^|;\\s*)nuxt-color-mode=(light|dark)(?:;|$)/);if(m)t=m[1]}' +
    `}catch{}document.documentElement.classList.add(t||${JSON.stringify(DEFAULT_SETTINGS.theme)})`;

// The desktop renderer starts in the default theme; main sends the saved one
// with its settings, and the startup overlay covers the window until then.
const DEFAULT_THEME_CLASS_BODY = `document.documentElement.classList.add(${JSON.stringify(DEFAULT_SETTINGS.theme)})`;

// Seed compact layout before first paint on browser shells (web, Android,
// Chrome extension) so phones never flash desktop chrome; useCompactViewport
// owns updates after boot.
const COMPACT_SHELL_MEDIA_QUERY = '(max-width: 640px), (pointer: coarse) and (max-height: 500px)';
const COMPACT_LAYOUT_BODY =
    `try{if(window.matchMedia&&window.matchMedia(${JSON.stringify(COMPACT_SHELL_MEDIA_QUERY)}).matches)` +
    "document.documentElement.setAttribute('data-shell-layout','compact')}catch{}";

export interface IStaticDocumentHeadOptions {
    pathname: string;
    siteUrl: string;
    landingUrl?: string | undefined;
    standaloneWebAppEnabled: boolean;
}

function escapeHtml(value: string) {
    return value.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;').replaceAll('"', '&quot;');
}

function serializeJsonLd(payload: unknown) {
    return JSON.stringify(payload).replaceAll('<', '\\u003c');
}

export function normalizeStaticDocumentPathname(rawPath: string) {
    const withoutQuery = rawPath.split(/[?#]/u, 1)[0] ?? '/';
    const strippedIndex = withoutQuery.replace(/\/index\.html$/iu, '') || '/';
    if (strippedIndex.length > 1 && strippedIndex.endsWith('/')) {
        return strippedIndex.slice(0, -1);
    }
    return strippedIndex;
}

export function isElectronPathname(pathname: string) {
    return pathname === '/electron' || pathname.startsWith('/electron/');
}

function readLinkAttribute(tag: string, name: string) {
    const match = new RegExp(`\\b${name}\\s*=\\s*(?:"([^"]*)"|'([^']*)'|([^\\s>]+))`, 'iu').exec(tag);
    return match?.[1] ?? match?.[2] ?? match?.[3] ?? null;
}

function isPrefetchLinkTag(tag: string) {
    const rel = readLinkAttribute(tag, 'rel');
    return rel !== null && rel.split(/\s+/u).some((token) => token.toLowerCase() === 'prefetch');
}

/**
 * Strips `<link rel="prefetch">` hints from Electron renderer HTML while keeping
 * `<link rel="modulepreload">` and `<link rel="preload">` intact. Desktop serves
 * local ASAR assets over `evb-viewer://app/` without an HTTP cache layer, so
 * speculative startup prefetches waste disk reads (including browser-only workers
 * and error pages) without speeding up later dynamic imports.
 */
export function stripElectronPrefetchLinks(headFragments: readonly string[], pathname: string): string[] {
    if (!isElectronPathname(normalizeStaticDocumentPathname(pathname))) {
        return [...headFragments];
    }

    const stripped: string[] = [];
    for (const fragment of headFragments) {
        const next = fragment.replace(/<link\b[^>]*>/giu, (tag) => (isPrefetchLinkTag(tag) ? '' : tag));
        if (next.length > 0) {
            stripped.push(next);
        }
    }
    return stripped;
}

function normalizeLandingOrigin(landingUrl: string | undefined) {
    const trimmed = landingUrl?.trim();
    if (!trimmed) {
        return FALLBACK_LANDING_URL;
    }
    try {
        const parsed = new URL(trimmed);
        if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
            parsed.hash = '';
            parsed.search = '';
            return parsed.toString();
        }
    } catch {
        // Fall back to canonical landing origin.
    }
    return FALLBACK_LANDING_URL;
}

export function buildStaticBootScriptTag(pathname: string) {
    const normalized = normalizeStaticDocumentPathname(pathname);
    const body = isElectronPathname(normalized)
        ? `(()=>{${SESSION_STORAGE_SHIM_BODY};${DEFAULT_THEME_CLASS_BODY}})();`
        : `(()=>{${SESSION_STORAGE_SHIM_BODY};${THEME_CLASS_BODY};${COMPACT_LAYOUT_BODY}})();`;
    return `<script>${body}</script>`;
}

const ENTRY_MODULE_SCRIPT_TAG_PATTERN = /<script\b(?=[^>]*\btype=(?:"module"|'module'|module\b))(?=[^>]*\bsrc=)(?![^>]*\bblocking=)/giu;

/**
 * Mark external Nuxt entry module scripts render-blocking so the browser defers
 * first paint (and holds the previous frame on reload) until the entry bundle
 * executes and mounts Vue synchronously in microtasks, preventing a blank
 * canvas on hard refresh in both light and dark modes.
 */
export function markEntryModuleScriptTagRenderBlocking(htmlFragment: string) {
    return htmlFragment.replace(ENTRY_MODULE_SCRIPT_TAG_PATTERN, '<script blocking="render"');
}

export function buildStaticRouteHeadTags(options: IStaticDocumentHeadOptions): string[] {
    const pathname = normalizeStaticDocumentPathname(options.pathname);

    if (isElectronPathname(pathname)) {
        return [`<title>${escapeHtml(enMessages.app.title)}</title>`, '<meta name="robots" content="noindex, nofollow">'];
    }

    if (pathname === '/about') {
        return [
            `<title>${escapeHtml(`${enMessages.about.title} | ${enMessages.app.title}`)}</title>`,
            '<meta name="robots" content="noindex, nofollow">',
        ];
    }

    if (pathname === '/privacy') {
        const privacyCanonical = new URL('/privacy', normalizeLandingOrigin(options.landingUrl)).toString();
        const privacySeo = PRIVACY_MESSAGES.en.seo;
        return [
            `<title>${escapeHtml(`${privacySeo.title} | ${enMessages.app.title}`)}</title>`,
            `<meta name="description" content="${escapeHtml(privacySeo.description)}">`,
            `<link rel="canonical" href="${escapeHtml(privacyCanonical)}">`,
        ];
    }

    if (pathname !== '/' || !options.standaloneWebAppEnabled) {
        return [];
    }

    const canonicalUrl = new URL('/', options.siteUrl).toString();
    const ogImageUrl = new URL(SEO_IMAGE_PATH, options.siteUrl).toString();
    const seo = enMessages.seo;
    const webTitle = enMessages.app.webTitle;

    const webApplicationLd = {
        '@context': 'https://schema.org',
        '@type': 'WebApplication',
        '@id': `${canonicalUrl}#app`,
        name: seo.title,
        applicationCategory: 'BusinessApplication',
        applicationSubCategory: 'Document Viewer',
        browserRequirements: 'Requires a modern web browser',
        operatingSystem: 'Web',
        description: seo.description,
        url: canonicalUrl,
        image: ogImageUrl,
        screenshot: {
            '@type': 'ImageObject',
            url: ogImageUrl,
            width: Number(SEO_IMAGE_WIDTH),
            height: Number(SEO_IMAGE_HEIGHT),
            caption: seo.screenshotAlt,
        },
        offers: {
            '@type': 'Offer',
            price: '0',
            priceCurrency: 'USD',
        },
        featureList: [seo.featurePdf, seo.featureAnnotate, seo.featureSearch, seo.featurePageOps, seo.featureExport, seo.featureMultiTab],
        inLanguage: [...LOCALE_CODES],
    };

    const webSiteLd = {
        '@context': 'https://schema.org',
        '@type': 'WebSite',
        '@id': `${canonicalUrl}#website`,
        name: webTitle,
        url: canonicalUrl,
    };

    const webPageLd = {
        '@context': 'https://schema.org',
        '@type': 'WebPage',
        '@id': `${canonicalUrl}#webpage`,
        name: seo.title,
        description: seo.description,
        url: canonicalUrl,
        isPartOf: { '@id': `${canonicalUrl}#website` },
        mainEntity: { '@id': `${canonicalUrl}#app` },
        primaryImageOfPage: {
            '@type': 'ImageObject',
            url: ogImageUrl,
        },
        inLanguage: 'en',
    };

    return [
        `<title>${escapeHtml(seo.title)}</title>`,
        `<meta name="description" content="${escapeHtml(seo.description)}">`,
        `<meta name="application-name" content="${escapeHtml(webTitle)}">`,
        '<meta name="robots" content="index, follow, max-image-preview:large, max-snippet:-1, max-video-preview:-1">',
        '<meta name="author" content="EVB Viewer">',
        `<meta property="og:title" content="${escapeHtml(seo.title)}">`,
        `<meta property="og:description" content="${escapeHtml(seo.description)}">`,
        '<meta property="og:type" content="website">',
        `<meta property="og:site_name" content="${escapeHtml(webTitle)}">`,
        `<meta property="og:url" content="${escapeHtml(canonicalUrl)}">`,
        `<meta property="og:image" content="${escapeHtml(ogImageUrl)}">`,
        `<meta property="og:image:width" content="${SEO_IMAGE_WIDTH}">`,
        `<meta property="og:image:height" content="${SEO_IMAGE_HEIGHT}">`,
        '<meta property="og:image:type" content="image/png">',
        `<meta property="og:image:alt" content="${escapeHtml(seo.previewAlt)}">`,
        '<meta property="og:locale" content="en">',
        '<meta name="twitter:card" content="summary_large_image">',
        `<meta name="twitter:title" content="${escapeHtml(seo.title)}">`,
        `<meta name="twitter:description" content="${escapeHtml(seo.description)}">`,
        `<meta name="twitter:image" content="${escapeHtml(ogImageUrl)}">`,
        `<meta name="twitter:image:alt" content="${escapeHtml(seo.previewAlt)}">`,
        `<link rel="canonical" href="${escapeHtml(canonicalUrl)}">`,
        `<script type="application/ld+json">${serializeJsonLd(webApplicationLd)}</script>`,
        `<script type="application/ld+json">${serializeJsonLd(webSiteLd)}</script>`,
        `<script type="application/ld+json">${serializeJsonLd(webPageLd)}</script>`,
    ];
}
