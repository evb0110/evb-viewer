import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { getIcons } from '@iconify/utils';
import { DEFAULT_LOCALE } from './packages/i18n-core/localeCodes';
import { LOCALE_DEFINITIONS } from './packages/i18n-core/localeDefinitions';
import { BROWSER_WASM_IMMUTABLE_CACHE } from './scripts/stage-browser-wasm.mjs';
import {
    isVercelBuildOutput,
    nuxtOutputDirectory,
    readBuildEnvironment,
    resolveBuildChunkHashSalt,
    resolveBuildGitSha,
} from './scripts/lib/build-environment.mjs';
import { USAGE_ANALYTICS_DEFAULT_ENDPOINT, USAGE_ANALYTICS_WEBSITE_IDS } from './packages/usage-analytics/defaults';
import { parseUsageAnalyticsOrigin } from './packages/usage-analytics/usageAnalytics';

const requireFromConfig = createRequire(import.meta.url);

type TIconifyCollection = Parameters<typeof getIcons>[0];

function isIconifyCollection(value: unknown): value is TIconifyCollection {
    return (
        typeof value === 'object' &&
        value !== null &&
        typeof Reflect.get(value, 'prefix') === 'string' &&
        typeof Reflect.get(value, 'icons') === 'object'
    );
}

const EVB_CUSTOM_ICON_NAMES = [
    'evb:file-type-djvu',
    'evb:file-type-document',
    'evb:file-type-image',
    'evb:file-type-pdf',
    'evb:print-current-page',
    'evb:provider-claude',
    'evb:provider-openai',
    'evb:provider-pi',
    'evb:scan-cleanup-scissors',
] as const;

// Nuxt Icon inlines whole Iconify collections into the Nitro server bundle (`ph` alone is
// ~4.5 MB of JSON), so the server bundle is narrowed to the same allowlist the client ships.
// An icon rendered without being listed here would resolve from neither bundle, hence the throw.
function buildIconBundles(iconNames: string[]) {
    const namesByPrefix = new Map<string, string[]>();
    for (const iconName of iconNames) {
        const segments = iconName.split(':');
        const [prefix, name] = segments;
        if (segments.length !== 2 || !prefix || !name) {
            throw new Error(`Invalid bundled icon name: ${iconName}`);
        }
        namesByPrefix.set(prefix, [...(namesByPrefix.get(prefix) ?? []), name]);
    }

    const collections = [...namesByPrefix].map(([prefix, names]) => {
        const source: unknown = requireFromConfig(`@iconify-json/${prefix}/icons.json`);
        if (!isIconifyCollection(source)) {
            throw new Error(`Unreadable icon collection: @iconify-json/${prefix}`);
        }

        const subset = getIcons(source, names, true);
        if (!subset) {
            throw new Error(`Unreadable icon collection: @iconify-json/${prefix}`);
        }

        const missing = subset.not_found ?? [];
        if (missing.length > 0) {
            throw new Error(`Icons missing from @iconify-json/${prefix}: ${missing.join(', ')}`);
        }
        return subset;
    });

    return {
        customCollections: [
            {
                prefix: 'evb',
                dir: './app/assets/icons',
            },
        ],
        serverBundle: { collections },
        clientBundle: {
            icons: [...iconNames, ...EVB_CUSTOM_ICON_NAMES],
            includeCustomCollections: true,
        },
    };
}

function isInvalidNuxtUiResizableImport(entry: unknown) {
    if (!entry || typeof entry !== 'object') {
        return false;
    }

    const from = Reflect.get(entry, 'from');
    const name = Reflect.get(entry, 'name');
    return (
        typeof name === 'string' &&
        typeof from === 'string' &&
        name === 'options' &&
        from.includes('@nuxt/ui/dist/runtime/composables/useResizable')
    );
}

const buildEnv = readBuildEnvironment(process.env);
const packageJson = requireFromConfig('./package.json') as { version?: unknown };
// Release builds stamp package.json from their tag. A hosted deploy builds an
// untagged main commit, so scripts/deployVercelPrivate.mjs names it instead, and
// a hosted build without that name would report a stale version.
const appVersion = buildEnv.EVB_APP_VERSION?.trim() || String(packageJson.version);
const buildGitSha = resolveBuildGitSha(buildEnv);
const buildChunkHashSalt = resolveBuildChunkHashSalt({
    appVersion,
    buildGitSha,
});
if (isVercelBuildOutput(buildEnv) && !buildEnv.EVB_APP_VERSION?.trim()) {
    throw new Error('Hosted viewer builds need EVB_APP_VERSION; deploy with `pnpm run deploy:web`, which names it from the release tag.');
}
const isAndroidBuild = buildEnv.EVB_ANDROID_BUILD === '1';
// Hosted browser builds report to Sentry only when a DSN is configured; the
// desktop renderer sends through Electron main instead. Source maps are
// emitted only for a build that uploads them (scripts/upload-sentry-sourcemaps.mjs).
const sentryBrowserDsn = (isAndroidBuild ? buildEnv.SENTRY_ANDROID_DSN : buildEnv.SENTRY_BROWSER_DSN)?.trim() ?? '';
const sentryBrowserIngestOrigin = sentryBrowserDsn ? new URL(sentryBrowserDsn).origin : '';
const emitSourceMaps = Boolean(buildEnv.SENTRY_AUTH_TOKEN);
const nitroOutputDir = nuxtOutputDirectory(buildEnv);
const nitroOutput = isVercelBuildOutput(buildEnv)
    ? // Let Nitro's Vercel preset keep Build Output API directories as static/ and functions/.
      { dir: nitroOutputDir }
    : {
          dir: nitroOutputDir,
          publicDir: `${nitroOutputDir}/public`,
          serverDir: `${nitroOutputDir}/server`,
      };

const isDev = buildEnv.NODE_ENV !== 'production';
const isolatedNuxtBuildDir = buildEnv.EVB_NUXT_BUILD_DIR?.trim();
// Both client shells serve /index.html. Chrome reserves root names that
// start with "_", and Android's asset packager skips underscore directories.
const isBrowserExtensionBuild = buildEnv.EVB_BROWSER_EXTENSION_BUILD === '1';
const isClientShellBuild = isBrowserExtensionBuild || isAndroidBuild;
const analyticsEnabled = !isClientShellBuild && buildEnv.NUXT_PUBLIC_ANALYTICS_ENABLED === '1';
const analyticsEndpoint = isClientShellBuild ? '' : buildEnv.NUXT_PUBLIC_ANALYTICS_ENDPOINT?.trim() || USAGE_ANALYTICS_DEFAULT_ENDPOINT;
const analyticsWebsiteId = isClientShellBuild ? '' : buildEnv.NUXT_PUBLIC_ANALYTICS_WEBSITE_ID?.trim() || USAGE_ANALYTICS_WEBSITE_IDS.web;
const analyticsOrigin = parseUsageAnalyticsOrigin(analyticsEndpoint);
// Release shared builds only pack `nuxt-output/public` for the Electron
// desktop shell (`/electron`). Skipping SSR, Nitro `node-server` bundling, and
// web-only prerendered routes avoids ~33s of unused server work on every cut;
// exact-SHA `ci.yml` `strict_build` still gates the full SSR/Nitro web build.
const isDesktopOnlyBuild = buildEnv.EVB_DESKTOP_ONLY_BUILD === '1';
// Dynamic web hosts (Nitro / Vercel) render `/` with request-time SSR using
// first-party state cookies so menubar tools, theme, UI scale, install hint,
// and Recent Files paint without jumps. Static-only targets (Yandex Object
// Storage mirror and client shells) explicitly opt into prerendering `/`.
const shouldPrerenderRoot = isClientShellBuild || (!isDesktopOnlyBuild && buildEnv.NUXT_PRERENDER_ROOT === '1');
const isolatedNuxtViteCacheDir = buildEnv.EVB_NUXT_VITE_CACHE_DIR?.trim();
const enableNuxtCompatibilityV5 = buildEnv.EVB_NUXT_COMPATIBILITY_VERSION === '5';
const appShellCacheHeaders = {
    // Firefox excludes no-store documents from BFCache. The clean browser
    // workspace must be restorable offline; revalidation still keeps a new
    // navigation current without disabling in-memory history restoration.
    'cache-control': 'no-cache, max-age=0, must-revalidate',
    pragma: 'no-cache',
    expires: '0',
} as const;
const appContentSecurityPolicy = [
    "default-src 'self'",
    "script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'",
    "script-src-attr 'none'",
    "style-src 'self' 'unsafe-inline'",
    "img-src 'self' data: blob:",
    "font-src 'self' data:",
    // Browser OCR downloads its pinned language models from GitHub (getOcrModelDownloadUrl).
    `connect-src 'self' blob: https://raw.githubusercontent.com/evb0110/evb-ocr-models/${isDev ? ' ws: wss:' : ''}${sentryBrowserIngestOrigin ? ` ${sentryBrowserIngestOrigin}` : ''}${analyticsOrigin ? ` ${analyticsOrigin}` : ''}`,
    "worker-src 'self' blob:",
    "frame-src 'self' blob:",
    "object-src 'none'",
    "base-uri 'self'",
    "frame-ancestors 'none'",
    "form-action 'self'",
].join('; ');
// COOP with COEP makes the hosted app cross-origin isolated, which the
// threaded scan cleanup engine needs (shared memory between workers). Worker
// scripts must carry COEP too, or an isolated page cannot start them.
// `credentialless` would admit more cross-origin content, but Safari lacks it.
const appSecurityHeaders = {
    'Content-Security-Policy': appContentSecurityPolicy,
    'Cross-Origin-Opener-Policy': 'same-origin',
    'Cross-Origin-Embedder-Policy': 'require-corp',
    'Cross-Origin-Resource-Policy': 'same-origin',
    'X-Frame-Options': 'DENY',
    'X-Content-Type-Options': 'nosniff',
    'Referrer-Policy': 'strict-origin-when-cross-origin',
    'Permissions-Policy': 'camera=(), microphone=(), geolocation=(), payment=(), usb=(), serial=()',
} as const;
const withAppSecurityHeaders = (headers: Record<string, string> = {}) => ({
    ...appSecurityHeaders,
    ...headers,
});
// The desktop app serves its renderer through electron/protocol.ts without
// these headers, so it is never isolated; the dev server's Electron routes
// match it. Nitro merges the '/**' rule into every route, so the value is set.
const electronShellHeaders = withAppSecurityHeaders({
    ...appShellCacheHeaders,
    'Cross-Origin-Embedder-Policy': 'unsafe-none',
    'X-Robots-Tag': 'noindex, nofollow',
});
// The workspace scanner asks for camera access only after a user chooses
// Capture. Chrome-extension/static documents and non-workspace routes retain
// the default camera denial; microphone access is never needed.
const workspaceCameraHeaders = isBrowserExtensionBuild
    ? {}
    : { 'Permissions-Policy': appSecurityHeaders['Permissions-Policy'].replace('camera=()', 'camera=(self)') };
const appDir = fileURLToPath(new URL('./app', import.meta.url));
const knownSourcemapWarningPlugins = new Set([
    '@tailwindcss/vite:generate:build',
    'nuxt:module-preload-polyfill',
    'nuxt:server-devonly:transform',
]);

interface IRollupLog {
    code?: string | undefined;
    message: string;
    plugin?: string | undefined;
}

function isKnownSourcemapWarning(log: IRollupLog) {
    if (log.code !== 'SOURCEMAP_BROKEN') {
        return false;
    }

    const plugin = log.plugin ?? log.message?.match(/a plugin \(([^)]+)\)/u)?.[1];
    return plugin ? knownSourcemapWarningPlugins.has(plugin) : false;
}

export default defineNuxtConfig({
    ...(isolatedNuxtBuildDir ? { buildDir: isolatedNuxtBuildDir } : {}),
    ...(enableNuxtCompatibilityV5 ? { future: { compatibilityVersion: 5 as const } } : {}),

    app: {
        ...(isClientShellBuild ? { buildAssetsDir: '/assets/' } : {}),
        head: {
            meta: [
                { charset: 'utf-8' },
                {
                    name: 'viewport',
                    content: 'width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content',
                },
                { name: 'theme-color', content: '#ffffff', media: '(prefers-color-scheme: light)' },
                { name: 'theme-color', content: '#1a1a1a', media: '(prefers-color-scheme: dark)' },
                { name: 'format-detection', content: 'telephone=no' },
            ],
            link: [
                {
                    rel: 'icon',
                    type: 'image/png',
                    sizes: '16x16',
                    href: isDev ? '/favicon-dev-16x16.png' : '/favicon-16x16.png?v=5',
                },
                {
                    rel: 'icon',
                    type: 'image/png',
                    sizes: '32x32',
                    href: isDev ? '/favicon-dev-32x32.png' : '/favicon-32x32.png?v=5',
                },
                {
                    rel: 'icon',
                    type: 'image/svg+xml',
                    href: isDev ? '/favicon-dev.svg' : '/favicon.svg?v=5',
                },
                {
                    rel: 'icon',
                    type: 'image/x-icon',
                    href: isDev ? '/favicon-dev.ico' : '/favicon.ico?v=5',
                },
                {
                    rel: 'apple-touch-icon',
                    sizes: '180x180',
                    href: '/apple-touch-icon.png',
                },
                // The UI font swaps in when it arrives; preloading the Latin subset
                // keeps initial transfer small while avoiding first-paint text reflow.
                {
                    rel: 'preload',
                    as: 'font',
                    type: 'font/woff2',
                    href: '/fonts/noto-sans/noto-sans-latin-variable.woff2',
                    crossorigin: 'anonymous',
                },
            ],
            // An extension page always has sessionStorage, and the client
            // head would add this script again as an inline one it may not run.
            script: isBrowserExtensionBuild
                ? []
                : [
                      {
                          innerHTML: `(()=>{try{void window.sessionStorage}catch{Object.defineProperty(window,'sessionStorage',{configurable:true,value:{getItem(){return null},setItem(){},removeItem(){}}})}})();`,
                      },
                  ],
        },
    },

    modules: [
        '@nuxt/ui',
        '@nuxt/icon',
        '@nuxtjs/i18n',
        // Register the shared control gallery only in Nuxt dev mode so production
        // routes and client/server bundles never import `app/dev/ControlGallery.vue`.
        (_options, nuxt) => {
            if (!nuxt.options.dev) {
                return;
            }
            nuxt.hook('pages:extend', (pages) => {
                pages.push({
                    name: 'dev-controls',
                    path: '/_dev/controls',
                    file: fileURLToPath(new URL('./app/dev/ControlGallery.vue', import.meta.url)),
                });
            });
        },
    ],

    // Every font this app renders is bundled and declared with an explicit
    // @font-face in app/assets/css. @nuxt/ui pulls in @nuxt/fonts, whose
    // remote providers would otherwise probe api.fontshare.com and Google
    // during the build, putting a third-party host on the build's critical
    // path. 'local' disables every other provider.
    fonts: {
        provider: 'local',
    },

    components: [
        {
            path: '~/components',
            pathPrefix: false,
        },
        {
            path: '~/modules/pdf-viewer/components',
            pathPrefix: false,
            extensions: ['vue'],
        },
        {
            path: '~/modules/workspace-shell/components',
            pathPrefix: false,
            extensions: ['vue'],
        },
    ],

    css: [
        '~/assets/css/app-shell-critical.scss',
        '~/assets/css/main.css',
        '~/assets/css/toolbar-menu.scss',
        '~/assets/css/annotation-fonts.scss',
        // Nuxt can mount an async component even when its stylesheet failed.
        // Keep page geometry, canvas sizing and layer placement in the shell.
        '~/assets/css/pdf-layers.scss',
        '~/assets/css/pdf-viewer.scss',
    ],

    // Keep Nuxt's server renderer active so `/` renders personalized browser
    // state directly from first-party cookies on dynamic web hosts (Vercel /
    // Node), while static-only targets opt into prerendering via NUXT_PRERENDER_ROOT=1.
    ssr: !isClientShellBuild && !isDesktopOnlyBuild,
    // An extension page runs no inline script, and an inline import map counts as one.
    ...(isBrowserExtensionBuild
        ? {
              experimental: { entryImportMap: false },
          }
        : {}),

    // Disable SPA loading template - causes jerky size changes due to scrollbar appearance
    spaLoadingTemplate: false,

    devtools: { enabled: false },

    devServer: { port: 3235 },

    ignore: [
        'resources/djvulibre/**',
        'resources/poppler/**',
        'resources/qpdf/**',
        'resources/tesseract/**',
        // Client shells send no web analytics; exclude the client plugin and omit
        // the analytics endpoint and website ID from their runtime config.
        ...(isClientShellBuild ? ['**/plugins/webAnalytics.client.ts'] : []),
    ],

    colorMode: {
        preference: 'light',
        // The settings capability owns the durable, hardened theme cookie.
        // Session storage keeps Nuxt's bootstrap off that cookie and avoids
        // the localStorage getter before application code hydrates.
        storage: 'sessionStorage',
        disableTransition: true,
    },

    hooks: {
        // Nuxt UI's scanner can leak a non-exported `options` symbol from useResizable into #imports.
        // Removing it here prevents runtime ESM import errors during app bootstrap.
        'imports:extend': (imports) => {
            for (let index = imports.length - 1; index >= 0; index -= 1) {
                if (isInvalidNuxtUiResizableImport(imports[index])) {
                    imports.splice(index, 1);
                }
            }
        },
    },

    alias: {
        '@app': appDir,
        '@contracts': fileURLToPath(new URL('./packages/contracts', import.meta.url)),
        '@document-store': fileURLToPath(new URL('./packages/document-store', import.meta.url)),
        '@pdf-core': fileURLToPath(new URL('./packages/pdf-core', import.meta.url)),
        '@djvu-core': fileURLToPath(new URL('./packages/djvu-core', import.meta.url)),
        '@ocr-core': fileURLToPath(new URL('./packages/ocr-core', import.meta.url)),
        '@wasm-runtime': fileURLToPath(new URL('./packages/wasm-runtime', import.meta.url)),
        '@i18n-core': fileURLToPath(new URL('./packages/i18n-core', import.meta.url)),
        '@i18n-app': fileURLToPath(new URL('./packages/i18n-app', import.meta.url)),
        '@releaseSelection': fileURLToPath(new URL('./packages/release-selection', import.meta.url)),
        '@usageAnalytics': fileURLToPath(new URL('./packages/usage-analytics', import.meta.url)),
        '@root-package': fileURLToPath(new URL('./package.json', import.meta.url)),
        '@server': fileURLToPath(new URL('./server', import.meta.url)),
    },

    runtimeConfig: {
        public: {
            appVersion,
            standaloneWebAppEnabled: !isClientShellBuild && !isDesktopOnlyBuild,
            sentry: {
                dsn: sentryBrowserDsn,
                release: `evb-viewer-web@${appVersion}`,
                environment: buildEnv.VERCEL_ENV || 'development',
            },
            analyticsEnabled,
            analyticsEndpoint,
            analyticsWebsiteId,
            landingUrl: buildEnv.NUXT_PUBLIC_LANDING_URL || 'https://evb-viewer.com',
            siteUrl: buildEnv.NUXT_PUBLIC_SITE_URL || 'https://web.evb-viewer.com',
        },
    },

    routeRules: isDesktopOnlyBuild
        ? {
              '/electron': {
                  prerender: true,
                  ssr: false,
                  headers: electronShellHeaders,
              },
              '/electron/**': {
                  prerender: true,
                  ssr: false,
                  headers: electronShellHeaders,
              },
          }
        : {
              '/robots.txt': { prerender: true, headers: withAppSecurityHeaders() },
              '/sitemap.xml': { prerender: true, headers: withAppSecurityHeaders() },
              '/electron': {
                  prerender: true,
                  ssr: false,
                  headers: electronShellHeaders,
              },
              '/electron/**': {
                  prerender: true,
                  ssr: false,
                  headers: electronShellHeaders,
              },
              '/': shouldPrerenderRoot
                  ? {
                        prerender: true,
                        headers: withAppSecurityHeaders({ ...appShellCacheHeaders, ...workspaceCameraHeaders }),
                    }
                  : {
                        // DO NOT REVERT `/` TO PRERENDERING on dynamic web hosts:
                        // request-time SSR reads first-party state cookies (locale,
                        // theme, uiScale, browser capabilities, install hint, Recent
                        // Files) to prevent menubar and Start-page jumps. `private,
                        // no-cache` + `Vary: Cookie` prevents shared CDN caching while
                        // keeping browser BFCache working (never use `no-store`).
                        headers: withAppSecurityHeaders({
                            ...appShellCacheHeaders,
                            'cache-control': 'private, no-cache, max-age=0, must-revalidate',
                            vary: 'Cookie',
                            ...workspaceCameraHeaders,
                        }),
                    },
              '/_payload.json': {
                  headers: withAppSecurityHeaders(appShellCacheHeaders),
              },
              '/**/_payload.json': {
                  headers: withAppSecurityHeaders(appShellCacheHeaders),
              },
              '/wasm/by-content/**': {
                  headers: withAppSecurityHeaders({ 'cache-control': BROWSER_WASM_IMMUTABLE_CACHE }),
              },
              '/_nuxt/builds/**': {
                  headers: withAppSecurityHeaders(appShellCacheHeaders),
              },
              '/workspace': {
                  // Compatibility entry only. Keep the browser workspace SSR/SSG surface
                  // canonical at `/` so refresh does not hit a SPA-only shell.
                  redirect: { to: '/', statusCode: 302 },
                  headers: withAppSecurityHeaders({
                      ...appShellCacheHeaders,
                      ...workspaceCameraHeaders,
                      'X-Robots-Tag': 'noindex, nofollow',
                  }),
              },
              '/privacy': {
                  prerender: true,
                  headers: withAppSecurityHeaders(),
              },
              '/**': {
                  headers: appSecurityHeaders,
              },
          },

    sourcemap: {
        server: false,
        client: emitSourceMaps ? 'hidden' : false,
    },

    typescript: {
        tsConfig: {
            vueCompilerOptions: {
                checkUnknownComponents: true,
                checkUnknownDirectives: true,
                strictVModel: true,
            },
        },
    },

    i18n: {
        restructureDir: 'app',
        locales: LOCALE_DEFINITIONS.map((locale) => ({
            ...locale,
            file: 'loadLocale.ts',
        })),
        defaultLocale: DEFAULT_LOCALE,
        baseUrl: buildEnv.NUXT_PUBLIC_SITE_URL || 'https://web.evb-viewer.com',
        langDir: 'i18n/runtime-locales/',
        strategy: 'no_prefix',
        detectBrowserLanguage: {
            useCookie: true,
            cookieKey: 'i18n_redirected',
            cookieSecure: buildEnv.NODE_ENV === 'production',
            redirectOn: 'root',
        },
    },

    icon: buildIconBundles([
        'ph:brain',
        'ph:terminal',
        'ph:wrench',
        'ph:arrow-down',
        'ph:arrow-down-left',
        'ph:arrow-down-right',
        'ph:arrow-left',
        'ph:arrow-right',
        'ph:arrow-up',
        'ph:arrow-up-left',
        'ph:text-b-bold',
        'ph:book-open',
        'ph:bookmark',
        'ph:bounding-box',
        'ph:check',
        'ph:caret-down',
        'ph:caret-left',
        'ph:caret-right',
        'ph:caret-up',
        'ph:caret-up-down',
        'ph:caret-double-left',
        'ph:caret-double-right',
        'ph:warning-circle',
        'ph:check-circle',
        'ph:stop',
        'ph:star',
        'ph:star-fill',
        'ph:lightning-fill',
        'ph:stop-circle',
        'ph:x-circle',
        'ph:clock',
        'ph:scan',
        'ph:text-aa',
        'ph:text-columns',
        'ph:text-align-center',
        'ph:copy',
        'ph:stack-plus',
        'ph:crop',
        'ph:dots-three',
        'ph:dots-three-vertical-bold',
        'ph:dot-outline',
        'ph:arrow-square-out',
        'ph:eye',
        'ph:eye-slash',
        'ph:file',
        'ph:file-plus',
        'ph:file-text',
        'ph:files',
        'ph:folder',
        'ph:folder-open',
        'ph:gauge',
        'ph:globe',
        'ph:hand',
        'ph:hash',
        'ph:highlighter',
        'ph:image',
        'ph:images',
        'ph:info',
        'ph:text-italic',
        'ph:lightbulb',
        'ph:lightning',
        'ph:link-simple',
        'ph:link-simple-break',
        'ph:list',
        'ph:lock',
        'ph:lock-open',
        'ph:circle-notch',
        'ph:rows',
        'ph:tree-view',
        'ph:crosshair-simple',
        'ph:chat-circle-text',
        'ph:chat',
        'ph:chat-circle-dots',
        'ph:sparkle',
        'ph:monitor',
        'ph:download-simple',
        'ph:moon',
        'ph:arrows-out-line-horizontal',
        'ph:arrows-out-cardinal',
        'ph:arrows-out-line-vertical',
        'ph:sidebar-simple',
        'ph:pen-nib',
        'ph:plus',
        'ph:pencil',
        'ph:printer',
        'ph:pencil-simple-line',
        'ph:dots-six-vertical',
        'ph:arrows-clockwise',
        'ph:floppy-disk',
        'ph:floppy-disk-back',
        'ph:magnifying-glass',
        'ph:scroll',
        'ph:sun',
        'ph:cursor-text',
        'ph:trash',
        'ph:text-t',
        'ph:warning',
        'ph:bug',
        'ph:question',
        'ph:arrow-u-up-left',
        'ph:upload',
        'ph:user',
        'ph:x',
        'ph:magnifying-glass-plus',
        'ph:play',
        'ph:frame-corners',
        'ph:magic-wand',
        'ph:arrow-u-up-right',
        'ph:text-underline',
        'ph:text-strikethrough',
        'ph:waves',
        'ph:square',
        'ph:circle',
        'ph:clipboard-text',
        'ph:scissors',
        'ph:selection-all',
        'ph:minus',
        'ph:arrow-up-right',
        'ph:arrow-line-right',
        'ph:square-split-horizontal',
        'ph:square-split-vertical',
        'ph:gear',
        'ph:sliders-horizontal',
        'ph:note',
        'circle-flags:gb',
        'circle-flags:ru',
        'circle-flags:fr',
        'circle-flags:de',
        'circle-flags:es',
        'circle-flags:it',
        'circle-flags:pt',
        'circle-flags:br',
        'circle-flags:nl',
        'ph:export',
        'ph:share-network',
        'ph:file-arrow-down',
        'ph:arrow-clockwise',
        'ph:arrow-counter-clockwise',
        'ph:corners-out',
        'ph:corners-in',
    ]),

    vite: {
        ...(isolatedNuxtViteCacheDir ? { cacheDir: isolatedNuxtViteCacheDir } : {}),
        plugins: [
            {
                // Vite's preload-helper substitutes __VITE_PRELOAD__ dependency
                // maps during generateBundle after Rolldown finalizes chunk
                // hashes. Salting chunk hashes by release version and commit
                // SHA isolates immutable _nuxt/* cohorts so unchanged chunks
                // with updated preload maps never collide across releases.
                name: 'evb:release-chunk-hash',
                apply: 'build',
                augmentChunkHash: () => buildChunkHashSalt,
            },
            {
                // In development Vite serves /_nuxt/, worker scripts included,
                // before Nitro's route rules apply, and an isolated page starts
                // only workers whose script carries COEP. Set ahead of Vite's own
                // handlers so its 304 revalidations carry it too: WebKit reads the
                // policy from the 304, and `server.headers` leaves it off.
                // The desktop app serves its renderer without these headers
                // (electron/protocol.ts); in development the Electron renderer
                // loads from this server, so no response it gets carries COEP,
                // Nitro's route rules and static files included.
                name: 'evb:dev-cross-origin-embedder-policy',
                apply: 'serve',
                configureServer(server) {
                    server.middlewares.use((request, response, next) => {
                        if (request.headers['user-agent']?.includes(' Electron/')) {
                            const setHeader = response.setHeader.bind(response);
                            response.setHeader = (name, value) =>
                                name.toLowerCase() === 'cross-origin-embedder-policy' ? response : setHeader(name, value);
                        } else if (request.url?.startsWith('/_nuxt/')) {
                            // Nitro's route rules answer everything else.
                            response.setHeader('Cross-Origin-Embedder-Policy', 'require-corp');
                        }
                        next();
                    });
                },
            },
        ],
        // Scan Cleanup provenance names the source revision, as desktop does.
        define: {
            __EVB_BUILD_GIT_SHA__: JSON.stringify(buildGitSha),
            __EVB_ANDROID_SHELL__: isAndroidBuild,
            __EVB_ALLOW_OPFS_SWAP_PROBE__: isAndroidBuild,
        },
        $client: {
            build: {
                rollupOptions: {
                    output: {
                        // The Oxc mangler writes no `names` into source maps, so
                        // Sentry can only name a frame's function after its
                        // minified identifier. Keeping function and class names
                        // lets symbolicated stacks show the original function.
                        minify: { mangle: { keepNames: { function: true, class: true } } },
                    },
                },
            },
        },
        worker: {
            format: 'es',
            // Salt worker chunk hashes for COOP/COEP isolation and per-release
            // cohort separation so returning browsers and immutable mirrors
            // never reuse a prior build's worker chunk under the same URL.
            plugins: () => [
                {
                    name: 'evb:worker-coep-hash-salt',
                    augmentChunkHash: () => `evb-coep-worker-v1:${buildChunkHashSalt}`,
                },
            ],
            rolldownOptions: {
                output: { sourcemapExcludeSources: emitSourceMaps },
            },
        },
        css: {
            preprocessorOptions: {
                scss: {
                    additionalData: '@use "~/assets/css/transitions" as *;\n@use "~/assets/css/mixins" as app;\n',
                },
            },
        },
        build: {
            sourcemap: emitSourceMaps ? 'hidden' : false,
            // Electron desktop bundle tolerates larger chunks, but still split heavy vendors to keep rebuilds snappier.
            chunkSizeWarningLimit: 1400,
            rollupOptions: {
                onLog(level, log, handler) {
                    if (level === 'warn' && isKnownSourcemapWarning(log)) {
                        return;
                    }

                    handler(level, log);
                },
                output: {
                    sourcemapExcludeSources: emitSourceMaps,
                    codeSplitting: {
                        groups: [
                            {
                                name: 'vendor-vueuse',
                                test: /node_modules[\\/]@vueuse[\\/](?:core|math)[\\/]/,
                            },
                        ],
                    },
                },
            },
        },
        optimizeDeps: {
            include: [
                '@vueuse/core',
                '@vueuse/math',
                'agentation-vue3',
                'entities',
                'es-toolkit',
                'es-toolkit/array',
                'es-toolkit/function',
                'es-toolkit/math',
                'es-toolkit/object',
                'es-toolkit/predicate',
                'es-toolkit/promise',
                'es-toolkit/string',
                'fast-png',
                'marked',
                'unhead',
                'scule',
            ],
        },
        server: {
            watch: { usePolling: false },
            warmup: {
                // Pre-transform the initial route/module graph to reduce Electron cold-start blank time in dev.
                clientFiles: [
                    `${appDir}/app.vue`,
                    `${appDir}/pages/index.vue`,
                    `${appDir}/composables/useSettings.ts`,
                    `${appDir}/composables/useTypedI18n.ts`,
                ],
            },
        },
    },

    nitro: {
        sourceMap: false,
        // Nitro's ES2019 default cannot represent the BigInt literals used during prerendering.
        esbuild: { options: { target: 'esnext' } },
        // Vercel's Nuxt builder only recognizes Build Output API artifacts from
        // `.vercel/output`; local desktop flows still consume `nuxt-output`.
        output: nitroOutput,
        ...(isVercelBuildOutput(buildEnv)
            ? {
                  // Vercel's file tracer can omit modules re-exported only by this
                  // package's barrel, which leaves the server function unable to boot.
                  externals: { inline: ['@iconify/utils'] },
                  // Canonical filenames are staging inputs and desktop worker resources.
                  ignore: ['**/wasm/evb-*'],
              }
            : {}),
        ...(isDesktopOnlyBuild ? { preset: 'static' } : {}),
        prerender: {
            routes: isDesktopOnlyBuild
                ? ['/electron']
                : [...(shouldPrerenderRoot ? ['/'] : []), '/electron', '/workspace', '/privacy', '/robots.txt', '/sitemap.xml'],
        },
    },

    compatibilityDate: '2025-01-01',
});
