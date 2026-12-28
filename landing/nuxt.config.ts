import { fileURLToPath } from 'node:url';

import {
    DEFAULT_NIGHTLY_UPDATES_MIRROR_RELEASE_BASE_URL,
    DEFAULT_UPDATES_MIRROR_RELEASE_BASE_URL,
} from '../packages/contracts/updateMirrorDefaults.mjs';
import type { NuxtPage } from 'nuxt/schema';
import { LOCALE_CODES, type TLocale } from '../packages/i18n-core/localeCodes';
import { USAGE_ANALYTICS_DEFAULT_ENDPOINT, USAGE_ANALYTICS_WEBSITE_IDS } from '../packages/usage-analytics/defaults';
import { parseUsageAnalyticsOrigin } from '../packages/usage-analytics/usageAnalytics';
import { LANDING_PAGE_PATHS, localizeLandingPath, localizeRouteName } from './shared/localeRoutes';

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
// Each page also exists under every other locale's prefix (`prefix_except_default`);
// route names carry the locale so the app can read it from the matched route.
function localizePage(page: NuxtPage, locale: TLocale, isRoot: boolean): NuxtPage {
    return {
        ...page,
        ...(page.name ? { name: localizeRouteName(page.name, locale) } : {}),
        path: isRoot ? localizeLandingPath(page.path, locale) : page.path,
        ...(page.children ? { children: page.children.map((child) => localizePage(child, locale, false)) } : {}),
    };
}

// https://nuxt.com/docs/api/configuration/nuxt-config
export default defineNuxtConfig({
    ...(isolatedNuxtBuildDir ? { buildDir: isolatedNuxtBuildDir } : {}),
    ...(enableNuxtCompatibilityV5 ? { future: { compatibilityVersion: 5 as const } } : {}),

    modules: [
        '../packages/icons/nuxtModule',
        (_options, nuxt) => {
            nuxt.hook('pages:extend', (pages) => {
                const localized = LOCALE_CODES.flatMap((locale) => pages.map((page) => localizePage(page, locale, true)));
                pages.splice(0, pages.length, ...localized);
            });
        },
    ],

    devtools: { enabled: false },

    app: {
        head: {
            // Fixes the cascade-layer order before any stylesheet: server
            // rendering inlines component styles ahead of reset.css, and a
            // layer's first appearance sets its rank.
            style: [{ key: 'cascade-layers', innerHTML: '@layer app-reset, base, app-primitives;', tagPriority: 'critical' }],
        },
    },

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

    css: ['~/assets/css/reset.css', '~/assets/css/main.css'],

    alias: {
        '@contracts': fileURLToPath(new URL('../packages/contracts', import.meta.url)),
        '@i18n-core': fileURLToPath(new URL('../packages/i18n-core', import.meta.url)),
        '@releaseSelection': fileURLToPath(new URL('../packages/release-selection', import.meta.url)),
        '@usageAnalytics': fileURLToPath(new URL('../packages/usage-analytics', import.meta.url)),
    },

    runtimeConfig: {
        githubApiBase: process.env.NUXT_GITHUB_API_BASE || 'https://api.github.com',
        githubDownloadBase: process.env.NUXT_GITHUB_DOWNLOAD_BASE || 'https://github.com',
        githubOwner: process.env.NUXT_GITHUB_OWNER || 'evb0110',
        githubRepo: process.env.NUXT_GITHUB_REPO || 'evb-viewer',
        githubToken: process.env.NUXT_GITHUB_TOKEN || '',
        releaseMirrorBaseUrl: process.env.NUXT_RELEASE_MIRROR_BASE_URL || DEFAULT_UPDATES_MIRROR_RELEASE_BASE_URL,
        releaseNightlyMirrorBaseUrl: process.env.NUXT_RELEASE_NIGHTLY_MIRROR_BASE_URL || DEFAULT_NIGHTLY_UPDATES_MIRROR_RELEASE_BASE_URL,
        releaseStableTags: process.env.NUXT_RELEASE_STABLE_TAGS || '',
        releaseWithdrawnTags: process.env.NUXT_RELEASE_WITHDRAWN_TAGS || '',
        releaseMacCanaryPercent: process.env.NUXT_RELEASE_MAC_CANARY_PERCENT || '0',
        releaseMacCanaryTag: process.env.NUXT_RELEASE_MAC_CANARY_TAG || '',
        releaseWindowsTag: process.env.NUXT_RELEASE_WINDOWS_TAG || '',
        releaseLinuxTag: process.env.NUXT_RELEASE_LINUX_TAG || '',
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
        ...Object.fromEntries(
            LOCALE_CODES.flatMap((code) =>
                LANDING_PAGE_PATHS.map((path) => [
                    localizeLandingPath(path, code),
                    { prerender: true, headers: withLandingSecurityHeaders() },
                ]),
            ),
        ),
        '/robots.txt': {
            prerender: true,
            headers: withLandingSecurityHeaders(),
        },
        '/llms.txt': {
            prerender: true,
            headers: withLandingSecurityHeaders(),
        },
        '/sitemap.xml': {
            prerender: true,
            headers: withLandingSecurityHeaders(),
        },
        // Sitemap URLs search consoles may still hold from the former generator.
        '/sitemap_index.xml': { redirect: { to: '/sitemap.xml', statusCode: 301 } },
        '/__sitemap__/**': { redirect: { to: '/sitemap.xml', statusCode: 301 } },
        '/api/**': { headers: withLandingSecurityHeaders({ 'cache-control': 'private, no-store, max-age=0' }) },
        '/fonts/**': { headers: withLandingSecurityHeaders({ 'cache-control': 'public, max-age=86400, stale-while-revalidate=604800' }) },
        '/films/**': { headers: withLandingSecurityHeaders({ 'cache-control': 'public, max-age=86400' }) },
        '/**': { headers: landingSecurityHeaders },
    },

    // Validated against each @iconify-json collection when Nuxt loads.
    icons: {
        icons: [
            'ph:archive',
            'ph:arrow-left',
            'ph:arrow-right',
            'ph:check-square',
            'ph:file-arrow-down',
            'ph:link',
            'ph:sidebar-simple',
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
            'ph:arrows-out',
            'ph:arrows-in',
            'ph:arrow-counter-clockwise',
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

    compatibilityDate: '2025-01-15',
});
