import { resolve } from 'node:path';

const projectRoot = resolve(import.meta.dirname, '..');

export const VITEST_RESOLVE_ALIAS_ENTRIES = {
    // Nuxt's own alias for the generated build directory, so a test can read the
    // resolved component themes the app runs against instead of a copy of them.
    '#build': '.nuxt',
    '@app': 'app',
    '@contracts': 'packages/contracts',
    '@document-store': 'packages/document-store',
    '@node-runtime': 'packages/node-runtime',
    '@pdf-core': 'packages/pdf-core',
    '@djvu-core': 'packages/djvu-core',
    '@ocr-core': 'packages/ocr-core',
    '@wasm-runtime': 'packages/wasm-runtime',
    '@evb/scan-cleanup': 'packages/scan-cleanup',
    '@evb/scan-cleanup/core': 'packages/scan-cleanup/core',
    '@evb/scan-cleanup/adapters': 'packages/scan-cleanup/adapters',
    '@i18n-core': 'packages/i18n-core',
    '@i18n-app': 'packages/i18n-app',
    '@releaseSelection': 'packages/release-selection',
    '@usageAnalytics': 'packages/usage-analytics',
    '@scripts': 'scripts',
    '@server': 'server',
    '@landing': 'landing',
    // Imported landing components keep their i18n aliases without redirecting
    // the desktop application's general Nuxt `~` alias.
    '~/i18n': 'landing/app/i18n',
    '@tests': 'tests',
    '@root-package': 'package.json',
} as const satisfies Readonly<Record<string, string>>;

export function createVitestResolveAlias(root: string) {
    return Object.fromEntries(
        Object.entries(VITEST_RESOLVE_ALIAS_ENTRIES).map(([alias, relativePath]) => [alias, resolve(root, relativePath)]),
    ) as { readonly [K in keyof typeof VITEST_RESOLVE_ALIAS_ENTRIES]: string };
}

export const vitestResolveAlias = createVitestResolveAlias(projectRoot);

export const UNIT_CORE_TEST_FILES = [
    'tests/unit/contracts/**/*.test.ts',
    'tests/unit/helpers/**/*.test.ts',
    'tests/unit/i18n/**/*.test.ts',
    'tests/unit/packages/**/*.test.ts',
    'tests/unit/pdf/**/*.test.ts',
    'tests/unit/pdf-core/**/*.test.ts',
    'tests/unit/pdf-viewer/**/*.test.ts',
    'tests/unit/server/**/*.test.ts',
] as const;

export const UNIT_TEST_SETUP_FILES = ['tests/setup.ts', 'tests/setupDesktopWasmPins.ts'] as const;
