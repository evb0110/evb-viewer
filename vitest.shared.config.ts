import type {TestProjectConfiguration} from 'vitest/config';
import type {Reporter, TestCase, TestModule} from 'vitest/node';
import {fileURLToPath} from 'node:url';
import AutoImport from 'unplugin-auto-import/vite';
import Vue from '@vitejs/plugin-vue';
import {vitestResolveAlias} from './scripts/vitestResolveAlias.ts';
import {listNightlyElectronE2ELanes, listRequiredElectronE2ELanes} from './scripts/electron-e2e-lanes.mjs';

// The supervised browser CLI adds this reporter to verbose results for piped CI logs.
export default class BrowserIntegrationProgressReporter implements Reporter {
    onTestModuleStart(testModule: TestModule) {
        process.stdout.write(`[file started] ${testModule.relativeModuleId}\n`);
    }

    onTestCaseReady(test: TestCase) {
        if (test.options.mode === 'run' || test.options.mode === 'only') {
            process.stdout.write(`[test started] ${test.module.relativeModuleId} > ${test.fullName}\n`);
        }
    }

    onTestModuleEnd(testModule: TestModule) {
        const {duration} = testModule.diagnostic();
        process.stdout.write(`[file finished] ${testModule.relativeModuleId} (${(duration / 1000).toFixed(3)}s)\n`);
    }
}

const vitestResolveConfig = {alias: vitestResolveAlias};

// Mirrors `css.preprocessorOptions.scss.additionalData` in `nuxt.config.ts`, with
// the `~` alias spelled out, so a component's `<style lang="scss">` block compiles
// under Vitest exactly as it does in the app build. Sass reads the path out of a
// quoted string, where a Windows separator would be an escape, so keep it posix.
const scssPreprocessorOptions = {
    additionalData: `@use "${fileURLToPath(new URL('app/assets/css/transitions', import.meta.url)).replaceAll('\\', '/')}" as *;\n`,
};

const desktopWasmPinsSetup = 'tests/setupDesktopWasmPins.ts';
const unitTestSetupFiles = ['tests/setup.ts', desktopWasmPinsSetup];
const appUnitTestSetupFiles = [...unitTestSetupFiles, 'tests/setupApp.ts'];
export const unitSlowTestThresholdMs = 300;
export const electronE2ETeardownTimeoutMs = 30_000;

const vitestProjectNames = {
    unitCore: 'unit-core',
    unitApp: 'unit-app',
    unitElectron: 'unit-electron',
    unitScripts: 'unit-scripts',
    unitPolicy: 'unit-policy',
    browserIntegration: 'browser-integration',
    integrationWasm: 'integration-wasm',
    nativeIntegration: 'native-integration',
    electronBundleStaticIntegrity: 'electron-bundle-static-integrity',
} as const;

const electronBundleStaticIntegrityTestFiles = ['tests/unit/electron/bundleIntegrity.test.ts'];
const browserIntegrationTestFiles = ['tests/integration/browser/**/*.test.ts'];
const unitPolicyTestFiles = ['tests/unit/scripts/*Policy.test.ts'];

function createUnitAutoImportPlugin() {
    return AutoImport({
        imports: ['vue', {'vue-i18n': ['useI18n']}],
        dirs: ['app/composables/**'],
    });
}

function createUnitTestProject(
    name: string,
    include: string[],
    {
        autoImport = false,
        vueComponents = false,
        processCss = false,
        exclude = [],
        setupFiles,
        // Policy specs run process-changing CLI checks in child processes.
        isolate = name !== vitestProjectNames.unitPolicy,
        fileParallelism,
        maxWorkers,
    }: {
        autoImport?: boolean;
        vueComponents?: boolean;
        processCss?: boolean;
        exclude?: string[];
        setupFiles?: string[];
        isolate?: boolean;
        fileParallelism?: boolean;
        maxWorkers?: number;
    } = {},
) {
    const sourceRunImageCombine = (
        [vitestProjectNames.integrationWasm, vitestProjectNames.nativeIntegration, vitestProjectNames.unitElectron] as readonly string[]
    ).includes(name);
    return {
        plugins: [...(vueComponents ? [Vue()] : []), ...(autoImport ? [createUnitAutoImportPlugin()] : [])],
        resolve: vitestResolveConfig,
        ...(processCss ? {css: {preprocessorOptions: {scss: scssPreprocessorOptions}}} : {}),
        test: {
            name,
            include,
            exclude: [...electronBundleStaticIntegrityTestFiles, ...exclude],
            globals: false,
            isolate,
            ...(fileParallelism === undefined ? {} : {fileParallelism}),
            ...(maxWorkers === undefined ? {} : {maxWorkers}),
            // Timeouts catch hangs; they are not speed budgets. Each limit sits
            // several times above the slowest passing test of its layer on a
            // loaded CI runner, so runner noise cannot fail a correct test.
            ...(name === vitestProjectNames.browserIntegration || name === vitestProjectNames.nativeIntegration
                ? {
                      testTimeout: 120_000,
                      hookTimeout: 180_000,
                  }
                : {
                      testTimeout: 30_000,
                      hookTimeout: 60_000,
                  }),
            ...(name === vitestProjectNames.browserIntegration
                ? {
                      expect: {poll: {timeout: 15_000}},
                      globalSetup: ['scripts/run-browser-integration.mjs'],
                  }
                : {}),
            ...(processCss ? {css: true} : {}),
            ...(sourceRunImageCombine ? {globalSetup: ['tests/helpers/stageImageCombineWorkers.ts']} : {}),
            setupFiles: [
                ...(setupFiles ?? unitTestSetupFiles),
                ...(sourceRunImageCombine ? ['tests/helpers/useStagedImageCombineWorkers.ts'] : []),
            ],
        },
    } satisfies TestProjectConfiguration;
}

function createBundleIntegrityTestProject() {
    return {
        resolve: vitestResolveConfig,
        test: {
            name: vitestProjectNames.electronBundleStaticIntegrity,
            include: electronBundleStaticIntegrityTestFiles,
            globals: false,
            setupFiles: unitTestSetupFiles,
        },
    } satisfies TestProjectConfiguration;
}

function createElectronE2ETestProject({name, directory}: {name: string; directory: string}) {
    // A required lane runs two files at once on Linux CI, where every worker
    // owns a private X server (workerXvfbSetup.ts); on macOS concurrent apps
    // would share one clipboard and focus. Nightly lanes hold wall-clock
    // budgets on very large documents, so they always run one file at a time.
    const maxWorkers = directory.includes('/nightly/')
        ? 1
        : Math.max(1, Math.trunc(Number(process.env.EVB_E2E_MAX_WORKERS || (process.env.CI && process.platform === 'linux' ? 2 : 1))) || 1);
    return {
        resolve: vitestResolveConfig,
        test: {
            name,
            include: [`${directory}/*.e2e.test.ts`],
            globalSetup: ['tests/e2e/electron/globalSetup.ts'],
            setupFiles: ['tests/e2e/electron/helpers/workerXvfbSetup.ts', desktopWasmPinsSetup],
            globals: false,
            pool: 'forks',
            fileParallelism: maxWorkers > 1,
            maxWorkers,
            // Retry only session/fixture infrastructure failures, never an
            // assertion or user-flow failure.
            retry: process.env.CI
                ? {
                      condition: /\[INFRA\]/u,
                      count: 2,
                  }
                : 0,
            testTimeout: 300_000,
            hookTimeout: 300_000,
            expect: {poll: {timeout: 30_000}},
            sequence: {concurrent: false},
        },
    } satisfies TestProjectConfiguration;
}

export const vitestProjects = [
    createUnitTestProject(
        vitestProjectNames.unitCore,
        [
            'tests/unit/contracts/**/*.test.ts',
            'tests/unit/helpers/**/*.test.ts',
            'tests/unit/i18n/**/*.test.ts',
            'tests/unit/packages/**/*.test.ts',
            'tests/unit/pdf/**/*.test.ts',
            'tests/unit/pdf-core/**/*.test.ts',
            'tests/unit/pdf-viewer/**/*.test.ts',
            'tests/unit/server/**/*.test.ts',
        ],
        // These files change no process state (cwd, HOME, globals), so they
        // share one module graph: about twice as fast as a fresh one per file.
        {autoImport: true, isolate: false},
    ),
    createUnitTestProject(vitestProjectNames.integrationWasm, ['tests/integration/wasm/**/*.test.ts'], {maxWorkers: 2}),
    // This lane also needs external PDF oracles and the desktop build. nativePdfSearch
    // uses dist-electron/pdf-text-worker.js; ocrRasterCutoverHiddenElectron also needs
    // resources/tesseract/tessdata from the separately staged OCR archive.
    createUnitTestProject(vitestProjectNames.nativeIntegration, ['tests/integration/native/**/*.test.ts'], {
        setupFiles: unitTestSetupFiles,
        fileParallelism: false,
        maxWorkers: 1,
    }),
    createUnitTestProject(vitestProjectNames.browserIntegration, browserIntegrationTestFiles, {
        // Browser-integration specs mount real SFCs in a DOM environment and
        // hand the component's own rendered markup and its own compiled
        // styles to Chromium, so this project needs the app unit project's
        // Vue/auto-import/setup pipeline plus real CSS compilation.
        autoImport: true,
        vueComponents: true,
        processCss: true,
        setupFiles: appUnitTestSetupFiles,
    }),
    createUnitTestProject(vitestProjectNames.unitApp, ['tests/unit/app/**/*.test.ts'], {
        autoImport: true,
        vueComponents: true,
        setupFiles: appUnitTestSetupFiles,
    }),
    createUnitTestProject(vitestProjectNames.unitElectron, ['tests/unit/e2e/**/*.test.ts', 'tests/unit/electron/**/*.test.ts']),
    createUnitTestProject(vitestProjectNames.unitScripts, ['tests/unit/scripts/**/*.test.ts'], {exclude: [...unitPolicyTestFiles]}),
    createUnitTestProject(vitestProjectNames.unitPolicy, unitPolicyTestFiles),
    createBundleIntegrityTestProject(),
    ...[...listRequiredElectronE2ELanes(), ...listNightlyElectronE2ELanes()].map(createElectronE2ETestProject),
] satisfies TestProjectConfiguration[];
