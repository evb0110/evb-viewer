import { fileURLToPath } from 'node:url';

import { DEFAULT_LOCALE, LOCALE_CODES } from '../packages/i18n-core/localeCodes';
import { LOCALE_DEFINITIONS } from '../packages/i18n-core/localeDefinitions';
import { USAGE_ANALYTICS_DEFAULT_ENDPOINT, USAGE_ANALYTICS_WEBSITE_IDS } from '../packages/usage-analytics/defaults';
import { parseUsageAnalyticsOrigin } from '../packages/usage-analytics/usageAnalytics';

const isolatedNuxtBuildDir = process.env.EVB_NUXT_BUILD_DIR?.trim();
const enableNuxtCompatibilityV5 = process.env.EVB_NUXT_COMPATIBILITY_VERSION === '5';
const landingAnalyticsEndpoint = process.env.NUXT_PUBLIC_ANALYTICS_ENDPOINT?.trim() || USAGE_ANALYTICS_DEFAULT_ENDPOINT;
const landingAnalyticsWebsiteId = process.env.NUXT_PUBLIC_ANALYTICS_WEBSITE_ID?.trim() || USAGE_ANALYTICS_WEBSITE_IDS.landing;
const landingAnalyticsOrigin = parseUsageAnalyticsOrigin(landingAnalyticsEndpoint);
const landingContentSecurityPolicy = [
    "default-src 'self'",
    "script-src 'self' 'unsafe-inline'",
    "script-src-attr 'none'",
    "style-src 'self' 'unsafe-inline'",
    "img-src 'self' data:",
    "font-src 'self' data:",
    `connect-src 'self'${landingAnalyticsOrigin ? ` ${landingAnalyticsOrigin}` : ''}`,
    "frame-src 'none'",
    "object-src 'none'",
    "base-uri 'self'",
    "frame-ancestors 'none'",
    "form-action 'self'",
].join('; ');
const landingSecurityHeaders = {
    'Content-Security-Policy': landingContentSecurityPolicy,
    'Cross-Origin-Opener-Policy': 'same-origin',
    'Cross-Origin-Resource-Policy': 'same-origin',
    'X-Frame-Options': 'DENY',
    'X-Content-Type-Options': 'nosniff',
    'Referrer-Policy': 'strict-origin-when-cross-origin',
    'Permissions-Policy': 'camera=(), microphone=(), geolocation=(), payment=(), usb=(), serial=()',
} as const;
const withLandingSecurityHeaders = (headers: Record<string, string> = {}) => ({
    ...landingSecurityHeaders,
    ...headers,
});
const landingHomePageHeaders = withLandingSecurityHeaders({
    'accept-ch': 'Sec-CH-UA-Platform, Sec-CH-UA-Arch, Sec-CH-Prefers-Color-Scheme',
    'cache-control': 'private, no-store, max-age=0',
    vary: 'Cookie, User-Agent, Sec-CH-UA-Platform, Sec-CH-UA-Arch, Sec-CH-Prefers-Color-Scheme',
});

// https://nuxt.com/docs/api/configuration/nuxt-config
export default defineNuxtConfig({
    ...(isolatedNuxtBuildDir ? { buildDir: isolatedNuxtBuildDir } : {}),
    ...(enableNuxtCompatibilityV5 ? { future: { compatibilityVersion: 5 as const } } : {}),

    modules: ['@nuxt/ui', '@nuxtjs/i18n', '@nuxtjs/sitemap'],

    colorMode: {
        storage: 'cookie',
        cookieAttrs: {
            maxAge: 60 * 60 * 24 * 180,
            path: '/',
            sameSite: 'lax',
            ...(process.env.NODE_ENV === 'production' ? { secure: true } : {}),
        },
        disableTransition: true,
    },

    devtools: { enabled: false },

    devServer: { port: 3777 },

    typescript: {
        tsConfig: {
            compilerOptions: {
                strict: true,
                exactOptionalPropertyTypes: true,
                noImplicitReturns: true,
                noFallthroughCasesInSwitch: true,
                noUncheckedIndexedAccess: true,
                noImplicitOverride: true,
                useUnknownInCatchVariables: true,
                strictBuiltinIteratorReturn: true,
                allowUnusedLabels: false,
                allowUnreachableCode: false,
                noUnusedLocals: true,
                noUnusedParameters: true,
                erasableSyntaxOnly: true,
                verbatimModuleSyntax: true,
                moduleDetection: 'force',
                isolatedModules: true,
                forceConsistentCasingInFileNames: true,
                skipLibCheck: true,
            },
            vueCompilerOptions: {
                checkUnknownComponents: true,
                checkUnknownDirectives: true,
                strictVModel: true,
            },
        },
    },

    css: ['~/assets/css/main.css'],

    alias: {
        '@contracts': fileURLToPath(new URL('../packages/contracts', import.meta.url)),
        '@i18n-core': fileURLToPath(new URL('../packages/i18n-core', import.meta.url)),
        '@releaseSelection': fileURLToPath(new URL('../packages/release-selection', import.meta.url)),
        '@usageAnalytics': fileURLToPath(new URL('../packages/usage-analytics', import.meta.url)),
    },

    runtimeConfig: {
        githubApiBase: process.env.NUXT_GITHUB_API_BASE || 'https://api.github.com',
        githubOwner: process.env.NUXT_GITHUB_OWNER || 'evb0110',
        githubRepo: process.env.NUXT_GITHUB_REPO || 'evb-viewer',
        githubToken: process.env.NUXT_GITHUB_TOKEN || '',
        releaseMirrorBaseUrl:
            process.env.NUXT_RELEASE_MIRROR_BASE_URL || 'https://vps-420c0bae.vps.ovh.net/api/mss-backend/api/evb-viewer/releases',
        releaseStableTags: process.env.NUXT_RELEASE_STABLE_TAGS || '',
        releaseWithdrawnTags: process.env.NUXT_RELEASE_WITHDRAWN_TAGS || '',
        releaseCanaryTag: process.env.NUXT_RELEASE_CANARY_TAG || '',
        releaseCanaryPercent: process.env.NUXT_RELEASE_CANARY_PERCENT || '0',
        public: {
            analyticsEnabled: process.env.NUXT_PUBLIC_ANALYTICS_ENABLED === '1',
            analyticsEndpoint: landingAnalyticsEndpoint,
            analyticsWebsiteId: landingAnalyticsWebsiteId,
            siteUrl: process.env.NUXT_PUBLIC_SITE_URL || process.env.NUXT_SITE_URL || 'https://evb-viewer.com',
            webAppUrl: process.env.NUXT_PUBLIC_WEB_APP_URL || 'https://web.evb-viewer.com',
        },
    },

    routeRules: {
        '/': { headers: landingHomePageHeaders },
        '/features': {
            prerender: true,
            headers: withLandingSecurityHeaders(),
        },
        '/docs': {
            prerender: true,
            headers: withLandingSecurityHeaders(),
        },
        '/privacy': {
            prerender: true,
            headers: withLandingSecurityHeaders(),
        },
        ...Object.fromEntries(
            LOCALE_CODES.filter((code) => code !== DEFAULT_LOCALE).flatMap((code) => [
                [`/${code}`, { headers: landingHomePageHeaders }],
                [
                    `/${code}/features`,
                    {
                        prerender: true,
                        headers: withLandingSecurityHeaders(),
                    },
                ],
                [
                    `/${code}/docs`,
                    {
                        prerender: true,
                        headers: withLandingSecurityHeaders(),
                    },
                ],
                [
                    `/${code}/privacy`,
                    {
                        prerender: true,
                        headers: withLandingSecurityHeaders(),
                    },
                ],
            ]),
        ),
        '/robots.txt': {
            prerender: true,
            headers: withLandingSecurityHeaders(),
        },
        '/api/**': { headers: withLandingSecurityHeaders({ 'cache-control': 'private, no-store, max-age=0' }) },
        '/fonts/**': { headers: withLandingSecurityHeaders({ 'cache-control': 'public, max-age=86400, stale-while-revalidate=604800' }) },
        '/films/**': { headers: withLandingSecurityHeaders({ 'cache-control': 'public, max-age=86400' }) },
        '/**': { headers: landingSecurityHeaders },
    },

    sitemap: {
        autoI18n: true,
        xslColumns: [
            {
                label: 'URL',
                width: '65%',
            },
            {
                label: 'Last Modified',
                select: 'sitemap:lastmod',
                width: '35%',
            },
        ],
    },

    i18n: {
        restructureDir: 'app',
        locales: LOCALE_DEFINITIONS.map((locale) => ({ ...locale })),
        defaultLocale: DEFAULT_LOCALE,
        baseUrl: process.env.NUXT_PUBLIC_SITE_URL || process.env.NUXT_SITE_URL || 'https://evb-viewer.com',
        langDir: 'locales/',
        strategy: 'prefix_except_default',
        detectBrowserLanguage: {
            useCookie: true,
            cookieKey: 'i18n_locale',
            cookieSecure: process.env.NODE_ENV === 'production',
            redirectOn: 'root',
        },
    },

    icon: {
        clientBundle: {
            icons: [
                'ph:archive',
                'ph:arrow-right',
                'ph:books',
                'ph:broom',
                'ph:download',
                'ph:export',
                'ph:files',
                'ph:github-logo',
                'ph:globe',
                'ph:google-chrome-logo',
                'ph:folder-open',
                'ph:highlighter',
                'ph:magnifying-glass',
                'ph:moon',
                'ph:pause-fill',
                'ph:play-fill',
                'ph:scroll',
                'ph:sidebar',
                'ph:list',
                'ph:pen-nib',
                'ph:scissors',
                'ph:student',
                'ph:sun',
                'ph:text-aa',
                'ph:text-t',
                'circle-flags:gb',
                'circle-flags:ru',
                'circle-flags:fr',
                'circle-flags:de',
                'circle-flags:es',
                'circle-flags:it',
                'circle-flags:pt',
                'circle-flags:br',
                'circle-flags:nl',
                'simple-icons:microsoft',
            ],
        },
    },

    compatibilityDate: '2025-01-15',
});
