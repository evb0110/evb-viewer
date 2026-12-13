import { resolve } from 'node:path';

const projectRoot = resolve(import.meta.dirname, '..');

export const vitestResolveAlias = {
    // Nuxt's own alias for the generated build directory, so a test can read the
    // resolved component themes the app runs against instead of a copy of them.
    '#build': resolve(projectRoot, '.nuxt'),
    '@app': resolve(projectRoot, 'app'),
    '@electron': resolve(projectRoot, 'electron'),
    '@electron-worker-bundles': resolve(projectRoot, 'packages/electron-worker-bundles'),
    '@contracts': resolve(projectRoot, 'packages/contracts'),
    '@document-store': resolve(projectRoot, 'packages/document-store'),
    '@node-runtime': resolve(projectRoot, 'packages/node-runtime'),
    '@pdf-core': resolve(projectRoot, 'packages/pdf-core'),
    '@pdf-engine': resolve(projectRoot, 'packages/pdf-engine'),
    '@evb/pdf-engine/node': resolve(projectRoot, 'packages/pdf-engine/node.ts'),
    '@evb/pdf-engine': resolve(projectRoot, 'packages/pdf-engine/index.ts'),
    '@djvu-core': resolve(projectRoot, 'packages/djvu-core'),
    '@ocr-core': resolve(projectRoot, 'packages/ocr-core'),
    '@wasm-runtime': resolve(projectRoot, 'packages/wasm-runtime'),
    '@evb/scan-cleanup': resolve(projectRoot, 'packages/scan-cleanup'),
    '@evb/scan-cleanup/core': resolve(projectRoot, 'packages/scan-cleanup/core'),
    '@evb/scan-cleanup/adapters': resolve(projectRoot, 'packages/scan-cleanup/adapters'),
    '@i18n-core': resolve(projectRoot, 'packages/i18n-core'),
    '@i18n-app': resolve(projectRoot, 'packages/i18n-app'),
    '@releaseSelection': resolve(projectRoot, 'packages/release-selection'),
    '@usageAnalytics': resolve(projectRoot, 'packages/usage-analytics'),
    '@scripts': resolve(projectRoot, 'scripts'),
    '@server': resolve(projectRoot, 'server'),
    '@landing': resolve(projectRoot, 'landing'),
    // Imported landing components keep their i18n aliases without redirecting
    // the desktop application's general Nuxt `~` alias.
    '~/i18n': resolve(projectRoot, 'landing/app/i18n'),
    '~/types/i18nComposer': resolve(projectRoot, 'landing/app/types/i18nComposer.ts'),
    '@tests': resolve(projectRoot, 'tests'),
    '@root-package': resolve(projectRoot, 'package.json'),
    electron: resolve(projectRoot, 'tests/mocks/electron.ts'),
} as const;
