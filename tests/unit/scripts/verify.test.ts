import { mkdirSync, mkdtempSync, utimesSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { removeTemporaryDirectorySync } from '@tests/helpers/removeTemporaryDirectory';
import { describe, expect, it } from 'vitest';

const repoRoot = fileURLToPath(new URL('../../../', import.meta.url));

interface IVerifyStep {
    args: string[];
    command: string;
    env?: Record<string, string>;
    group?: string;
    name: string;
}

interface IVerifyExports {
    buildVerifyPlan: (options: {
        cwd?: string;
        electronBuildStale?: boolean;
        env?: NodeJS.ProcessEnv;
        fileExists?: (relativePath: string) => boolean;
        files: string[] | null;
        full?: boolean;
        memoryBudgetMb?: number;
        mergeBase: string | null;
        noTests?: boolean;
        nuxtPrepareNeeded?: boolean;
    }) => {
        checks: IVerifyStep[];
        ciGated: string[];
        files: string[] | null;
        full: boolean;
        mergeBase: string | null;
        noTests: boolean;
        prerequisites: IVerifyStep[];
        requiredHostGates: Array<{ gates: string[]; host: string }>;
    };
    isElectronBuildStale: (cwd: string) => boolean;
    parseVerifyArgs: (argv?: string[]) => {
        base: string | null;
        full: boolean;
        json: boolean;
        noTests: boolean;
    };
    runChecksWithGroups: <T>(steps: IVerifyStep[], executor: (step: IVerifyStep) => Promise<T>) => Promise<T[]>;
}

interface INuxtTypecheckExports {
    computeNuxtPrepareKey: (options: { target?: 'landing' | 'root'; workspaceDir: string }) => string;
    resolveNuxtTypecheckRun: (options?: { argv?: string[]; cwd?: string; env?: NodeJS.ProcessEnv; memoryBudgetMb?: number }) => {
        cacheDir: string;
        cold: boolean;
        includeLanding: boolean;
        landingPrepareKey: string;
        landingPrepareKeyPath: string;
        parallelPhases: boolean;
        prepareKey: string;
        prepareKeyPath: string;
        runLanding: boolean;
        scoped: boolean;
        skipLandingPrepare: boolean;
        skipPrepare: boolean;
        workspaceDir: string;
    };
}

const verifyModule = (await import(pathToFileURL(path.resolve(repoRoot, 'scripts/verify.mjs')).href)) as IVerifyExports;
const nuxtTypecheckModule = (await import(
    pathToFileURL(path.resolve(repoRoot, 'scripts/run-nuxt-typecheck.mjs')).href
)) as INuxtTypecheckExports;

describe('verify CLI and plan selection', () => {
    it('parses CLI flags cleanly', () => {
        expect(verifyModule.parseVerifyArgs([])).toEqual({
            base: null,
            full: false,
            json: false,
            noTests: false,
        });
        expect(verifyModule.parseVerifyArgs(['--base', 'origin/main', '--full', '--no-tests', '--json'])).toEqual({
            base: 'origin/main',
            full: true,
            json: true,
            noTests: true,
        });
        expect(verifyModule.parseVerifyArgs(['--base=HEAD~1'])).toEqual({
            base: 'HEAD~1',
            full: false,
            json: false,
            noTests: false,
        });
        expect(() => verifyModule.parseVerifyArgs(['--unknown'])).toThrow(/Unknown argument/u);
    });

    it('uses --changed for unit-app and --scoped without landing for normal app edits', () => {
        const plan = verifyModule.buildVerifyPlan({
            env: {},
            fileExists: () => true,
            files: ['app/components/Foo.vue', 'scripts/verify.mjs'],
            memoryBudgetMb: 16_384,
            mergeBase: 'abc1234',
        });

        const typecheck = plan.checks.find((step) => step.name === 'typecheck');
        expect(typecheck?.args).toEqual(['scripts/run-nuxt-typecheck.mjs', '--all', '--scoped']);
        expect(typecheck?.env).toBeDefined();
        expect(Number(typecheck?.env?.EVB_TYPECHECK_WORKERS)).toBeGreaterThanOrEqual(2);
        expect(Number(typecheck?.env?.EVB_TYPECHECK_WORKERS)).toBeLessThanOrEqual(3);

        const unitApp = plan.checks.find((step) => step.name === 'vitest:unit-app');
        expect(unitApp?.args).toEqual(['exec', 'vitest', 'run', '--project', 'unit-app', '--changed', 'abc1234']);
        expect(unitApp?.group).toBe('vitest');

        const otherVitest = plan.checks.find((step) => step.name === 'vitest');
        expect(otherVitest?.args).toContain('--project');
        expect(otherVitest?.args).toContain('unit-scripts');
        expect(otherVitest?.args).not.toContain('unit-app');
        expect(otherVitest?.group).toBe('vitest');

        const stylelint = plan.checks.find((step) => step.name === 'stylelint');
        expect(stylelint?.args).toContain('app/components/Foo.vue');

        const prettier = plan.checks.find((step) => step.name === 'prettier');
        expect(prettier?.args).toEqual(['exec', 'prettier', '--check', '--ignore-unknown', 'app/components/Foo.vue', 'scripts/verify.mjs']);
    });

    it('runs full unit-app when config/setup files change', () => {
        const plan = verifyModule.buildVerifyPlan({
            env: {},
            fileExists: () => true,
            files: ['app/components/Foo.vue', 'nuxt.config.ts'],
            mergeBase: 'abc1234',
        });

        expect(plan.checks.find((step) => step.name === 'vitest:unit-app')).toBeUndefined();
        const vitest = plan.checks.find((step) => step.name === 'vitest');
        expect(vitest?.args).toContain('unit-app');
        expect(vitest?.args).not.toContain('--changed');
    });

    it('includes landing in scoped typecheck when landing files change', () => {
        const plan = verifyModule.buildVerifyPlan({
            env: {},
            fileExists: () => true,
            files: ['landing/app/pages/index.vue'],
            mergeBase: 'abc1234',
        });

        const typecheck = plan.checks.find((step) => step.name === 'typecheck');
        expect(typecheck?.args).toEqual(['scripts/run-nuxt-typecheck.mjs', '--all', '--scoped', '--include-landing']);
    });

    it('supports --full and --no-tests modes', () => {
        const fullPlan = verifyModule.buildVerifyPlan({
            env: {},
            fileExists: () => true,
            files: ['scripts/verify.mjs'],
            full: true,
            mergeBase: 'abc1234',
        });

        expect(fullPlan.checks.find((step) => step.name === 'typecheck')?.args).toEqual(['scripts/run-nuxt-typecheck.mjs', '--all']);
        expect(fullPlan.checks.find((step) => step.name === 'prettier')?.args).toEqual(['run', 'format:check']);
        expect(fullPlan.checks.find((step) => step.name === 'vitest:unit-app')).toBeUndefined();
        expect(fullPlan.checks.find((step) => step.name === 'vitest')?.args).toContain('unit-app');

        const noTestsPlan = verifyModule.buildVerifyPlan({
            env: {},
            fileExists: () => true,
            files: ['app/components/Foo.vue', 'electron/main.ts'],
            mergeBase: 'abc1234',
            noTests: true,
        });

        expect(noTestsPlan.checks.some((step) => step.name.startsWith('vitest'))).toBe(false);
        expect(noTestsPlan.prerequisites.some((step) => step.name === 'build:electron')).toBe(false);
        expect(noTestsPlan.checks.find((step) => step.name === 'typecheck')?.env).toBeUndefined();
    });

    it('serializes lint:rust and test:rust in one group and scopes test:rust to affected crates', async () => {
        const scopedRustPlan = verifyModule.buildVerifyPlan({
            env: {},
            fileExists: () => true,
            files: ['native/pdf-search/src/lib.rs'],
            memoryBudgetMb: 16_384,
            mergeBase: 'abc1234',
        });
        const lintRust = scopedRustPlan.checks.find((step) => step.name === 'lint:rust');
        const testRust = scopedRustPlan.checks.find((step) => step.name === 'test:rust');
        expect(lintRust?.group).toBe('rust');
        expect(testRust?.group).toBe('rust');
        expect(testRust?.command).toBe('node');
        expect(testRust?.args).toEqual(['scripts/test-rust.mjs', '-p', 'evb-pdf-search']);

        const workspaceRustPlan = verifyModule.buildVerifyPlan({
            env: {},
            fileExists: () => true,
            files: ['native/Cargo.toml'],
            memoryBudgetMb: 16_384,
            mergeBase: 'abc1234',
        });
        expect(workspaceRustPlan.checks.find((step) => step.name === 'test:rust')?.args).toEqual(['scripts/test-rust.mjs']);

        const events: string[] = [];
        const steps: IVerifyStep[] = [
            { name: 'js', command: 'echo', args: [] },
            { name: 'lint:rust', command: 'echo', args: [], group: 'rust' },
            { name: 'test:rust', command: 'echo', args: [], group: 'rust' },
        ];
        const results = await verifyModule.runChecksWithGroups(steps, async (step) => {
            events.push(`start:${step.name}`);
            await new Promise((resolve) => setTimeout(resolve, step.name === 'lint:rust' ? 25 : 5));
            events.push(`end:${step.name}`);
            return step.name;
        });
        expect(results).toEqual(['js', 'lint:rust', 'test:rust']);
        expect(events.indexOf('end:lint:rust')).toBeLessThan(events.indexOf('start:test:rust'));
        expect(events.indexOf('start:js')).toBeLessThan(events.indexOf('end:lint:rust'));
    });

    it('serializes heavy checks and caps Cargo jobs under 6 GiB memory budgets', () => {
        const constrainedPlan = verifyModule.buildVerifyPlan({
            env: {},
            fileExists: () => true,
            files: ['app/components/Foo.vue', 'native/pdf-search/src/lib.rs'],
            memoryBudgetMb: 6_144,
            mergeBase: 'abc1234',
        });

        expect(constrainedPlan.checks.find((step) => step.name === 'oxlint')?.group).toBeUndefined();
        expect(constrainedPlan.checks.find((step) => step.name === 'depcruise')?.group).toBe('heavy');
        expect(constrainedPlan.checks.find((step) => step.name === 'typecheck')?.group).toBe('heavy');
        expect(constrainedPlan.checks.find((step) => step.name === 'typecheck')?.env).toBeUndefined();
        expect(constrainedPlan.checks.find((step) => step.name === 'vitest:unit-app')?.group).toBe('heavy');
        expect(constrainedPlan.checks.find((step) => step.name === 'vitest')?.group).toBe('heavy');
        expect(constrainedPlan.checks.find((step) => step.name === 'lint:rust')?.group).toBe('heavy');
        expect(Number(constrainedPlan.checks.find((step) => step.name === 'lint:rust')?.env?.CARGO_BUILD_JOBS)).toBeLessThanOrEqual(2);
        expect(constrainedPlan.checks.find((step) => step.name === 'test:rust')?.group).toBe('heavy');

        const lowMemTypecheck = nuxtTypecheckModule.resolveNuxtTypecheckRun({
            argv: ['--all', '--scoped'],
            env: {},
            memoryBudgetMb: 6_144,
        });
        expect(lowMemTypecheck.parallelPhases).toBe(false);

        const highMemTypecheck = nuxtTypecheckModule.resolveNuxtTypecheckRun({
            argv: ['--all', '--scoped'],
            env: {},
            memoryBudgetMb: 16_384,
        });
        expect(highMemTypecheck.parallelPhases).toBe(true);
    });

    it('runs nuxt-prepare as a prerequisite when .nuxt is stale so depcruise and typecheck do not race', () => {
        const coldPlan = verifyModule.buildVerifyPlan({
            env: {},
            fileExists: () => true,
            files: ['app/components/Foo.vue'],
            mergeBase: 'abc1234',
            nuxtPrepareNeeded: true,
        });
        expect(coldPlan.prerequisites[0]).toEqual({
            name: 'nuxt-prepare',
            command: 'node',
            args: ['scripts/run-nuxt-typecheck.mjs', '--all', '--scoped', '--prepare-only'],
        });

        const warmPlan = verifyModule.buildVerifyPlan({
            env: {},
            fileExists: () => true,
            files: ['app/components/Foo.vue'],
            mergeBase: 'abc1234',
            nuxtPrepareNeeded: false,
        });
        expect(warmPlan.prerequisites.some((step) => step.name === 'nuxt-prepare')).toBe(false);
    });

    it('detects incomplete or WASM-stale Electron builds in isElectronBuildStale', async () => {
        const { WORKER_BUNDLES } = await import('@electron-worker-bundles/electronWorkerBundles.js');
        const root = mkdtempSync(path.join(tmpdir(), 'evb-electron-stale-'));
        try {
            mkdirSync(path.join(root, 'dist-electron', 'pdf-raster'), { recursive: true });
            mkdirSync(path.join(root, 'electron'), { recursive: true });
            mkdirSync(path.join(root, 'packages'), { recursive: true });
            mkdirSync(path.join(root, '.tmp'), { recursive: true });

            // Having only main.js is incomplete and must be treated as stale.
            writeFileSync(path.join(root, 'dist-electron', 'main.js'), 'export {};\n');
            expect(verifyModule.isElectronBuildStale(root)).toBe(true);

            const requiredOutputs = [
                'dist-electron/main.js',
                'dist-electron/preload.cjs',
                'dist-electron/package.json',
                'dist-electron/ephemeral-session-entry.mjs',
                'dist-electron/pdf-raster/index.html',
                'dist-electron/pdf-raster/preload.cjs',
                ...WORKER_BUNDLES.map((bundle) => `dist-electron/${bundle.fileName}`),
            ];
            const past = new Date(Date.now() - 60_000);
            const now = new Date();
            writeFileSync(path.join(root, 'electron', 'main.ts'), 'export {};\n');
            utimesSync(path.join(root, 'electron', 'main.ts'), past, past);
            writeFileSync(path.join(root, '.tmp', 'wasm-build-ids.json'), '{}\n');
            utimesSync(path.join(root, '.tmp', 'wasm-build-ids.json'), past, past);

            for (const rel of requiredOutputs) {
                const filePath = path.join(root, rel);
                mkdirSync(path.dirname(filePath), { recursive: true });
                writeFileSync(filePath, 'built\n');
                utimesSync(filePath, now, now);
            }
            expect(verifyModule.isElectronBuildStale(root)).toBe(false);

            // Refreshing staged WASM build IDs invalidates the Electron bundle.
            const future = new Date(Date.now() + 60_000);
            utimesSync(path.join(root, '.tmp', 'wasm-build-ids.json'), future, future);
            expect(verifyModule.isElectronBuildStale(root)).toBe(true);
        } finally {
            removeTemporaryDirectorySync(root);
        }
    });

    it('detects direct and helper-imported isolation requirements for Vitest selective isolation', async () => {
        const { fileRequiresIsolation } = (await import(pathToFileURL(path.resolve(repoRoot, 'vitest.shared.config.ts')).href)) as {
            fileRequiresIsolation: (filepath: string | undefined) => boolean;
        };

        // Pure unit test without mocks or global mutations reuses its worker.
        expect(fileRequiresIsolation(path.resolve(repoRoot, 'tests/unit/scripts/verify.test.ts'))).toBe(false);
        // Test importing a helper that calls vi.mock/vi.resetModules must be isolated.
        expect(
            fileRequiresIsolation(
                path.resolve(repoRoot, 'tests/unit/app/modules/workspace-shell/composables/usePageShortcutsPaging.test.ts'),
            ),
        ).toBe(true);
        // unit-core test calling vi.mock / vi.stubGlobal must be isolated.
        expect(fileRequiresIsolation(path.resolve(repoRoot, 'tests/unit/contracts/pdfImageCombineHostCodecs.test.ts'))).toBe(true);
        // Test calling vi.stubGlobal/vi.unstubAllGlobals must be isolated.
        expect(fileRequiresIsolation(path.resolve(repoRoot, 'tests/unit/app/utils/appVersion.test.ts'))).toBe(true);
    });
});

describe('Nuxt prepare key caching and scoping', () => {
    it('invalidates prepare key on config or auto-import file list changes, not auto-import file contents', () => {
        const root = mkdtempSync(path.join(tmpdir(), 'evb-prepare-key-'));
        try {
            mkdirSync(path.join(root, 'app', 'composables'), { recursive: true });
            mkdirSync(path.join(root, '.nuxt'), { recursive: true });
            mkdirSync(path.join(root, '.devkit', 'cache', 'typecheck'), { recursive: true });
            writeFileSync(path.join(root, 'nuxt.config.ts'), 'export default {};\n');
            writeFileSync(path.join(root, 'package.json'), '{"name":"test"}\n');
            writeFileSync(path.join(root, 'pnpm-lock.yaml'), 'lockfileVersion: 9.0\n');
            writeFileSync(path.join(root, 'app', 'composables', 'useFoo.ts'), 'export const useFoo = () => 1;\n');
            writeFileSync(path.join(root, '.nuxt', 'tsconfig.json'), '{}\n');

            const initialKey = nuxtTypecheckModule.computeNuxtPrepareKey({ target: 'root', workspaceDir: root });
            writeFileSync(path.join(root, '.devkit', 'cache', 'typecheck', 'prepare-key'), `${initialKey}\n`);

            const warm = nuxtTypecheckModule.resolveNuxtTypecheckRun({ argv: ['--all', '--scoped'], cwd: root, env: {} });
            expect(warm.skipPrepare).toBe(true);
            expect(warm.runLanding).toBe(false);

            const withLanding = nuxtTypecheckModule.resolveNuxtTypecheckRun({
                argv: ['--all', '--scoped', '--include-landing'],
                cwd: root,
                env: {},
            });
            expect(withLanding.runLanding).toBe(true);

            const cold = nuxtTypecheckModule.resolveNuxtTypecheckRun({ argv: ['--all', '--cold'], cwd: root, env: {} });
            expect(cold.skipPrepare).toBe(false);

            // Editing contents of an existing auto-import file does NOT invalidate the prepare key.
            writeFileSync(path.join(root, 'app', 'composables', 'useFoo.ts'), 'export const useFoo = () => 2;\n');
            expect(nuxtTypecheckModule.computeNuxtPrepareKey({ target: 'root', workspaceDir: root })).toBe(initialKey);

            // Adding a new auto-import file DOES invalidate the prepare key.
            writeFileSync(path.join(root, 'app', 'composables', 'useBar.ts'), 'export const useBar = () => 3;\n');
            const afterAddKey = nuxtTypecheckModule.computeNuxtPrepareKey({ target: 'root', workspaceDir: root });
            expect(afterAddKey).not.toBe(initialKey);
            const invalidated = nuxtTypecheckModule.resolveNuxtTypecheckRun({ argv: ['--all'], cwd: root, env: {} });
            expect(invalidated.skipPrepare).toBe(false);

            // Editing nuxt.config.ts DOES invalidate the prepare key.
            writeFileSync(path.join(root, 'nuxt.config.ts'), 'export default { ssr: false };\n');
            expect(nuxtTypecheckModule.computeNuxtPrepareKey({ target: 'root', workspaceDir: root })).not.toBe(afterAddKey);
        } finally {
            removeTemporaryDirectorySync(root);
        }
    });
});
