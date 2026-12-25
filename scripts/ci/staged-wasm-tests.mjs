#!/usr/bin/env node
/**
 * The tests that read the staged browser WASM (`public/wasm`), so CI can run
 * every other unit and save-integration test without waiting for that build.
 *
 *   node scripts/ci/staged-wasm-tests.mjs without --project <name>...
 *   node scripts/ci/staged-wasm-tests.mjs only
 *
 * Both modes read the one list below, so together they run each test file
 * exactly once. The projects in vitest.shared.config.ts leave the list out when
 * EVB_WITHOUT_STAGED_WASM=1, because Vitest ignores `--exclude` for projects.
 * A test that starts to need the WASM and is missing here fails
 * in the `without` jobs. No `without` job runs the integration-wasm project,
 * so `only` runs its whole directory instead of naming its files.
 */
import { spawnSync } from 'node:child_process';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { writeUnstagedBrowserWasmMap } from '../stage-browser-wasm.mjs';

export const WITHOUT_STAGED_WASM_ENV = 'EVB_WITHOUT_STAGED_WASM';

export const STAGED_WASM_TEST_DIRECTORY = 'tests/integration/wasm/';

export const STAGED_WASM_TESTS = Object.freeze([
    'tests/integration/native/desktopImageCombineEngine.test.ts',
    'tests/integration/native/desktopSearchSemanticsParity.test.ts',
    'tests/integration/native/desktopViewerDataAndLabels.test.ts',
    'tests/unit/app/modules/pdf-viewer/engine/renderPdfPageTiles.test.ts',
    'tests/unit/app/modules/pdf-viewer/runtime/pdfPageIdentityScope.test.ts',
    'tests/unit/app/modules/pdf-viewer/runtime/pdfTextLayer.test.ts',
    'tests/unit/app/platform/browserDjvuWorkerClient.test.ts',
    'tests/unit/app/platform/browserPageOpsTile.test.ts',
    'tests/unit/app/platform/browserSearchWorker.test.ts',
    'tests/unit/app/platform/djvujsLoader.test.ts',
    'tests/unit/app/platform/pdfJbig2Consumer.test.ts',
    'tests/unit/app/platform/rangePdfDocument.test.ts',
    'tests/unit/app/platform/searchCapability.test.ts',
    'tests/unit/contracts/admitNativeWasmTool.test.ts',
    'tests/unit/electron/djvuFidelityCorpusManifest.test.ts',
    'tests/unit/electron/djvuTextSearch.test.ts',
    'tests/unit/electron/djvuWasmHardening.test.ts',
    'tests/unit/packages/pdfEngine.test.ts',
    'tests/unit/packages/pdfEngineParity.test.ts',
    'tests/unit/packages/wasm-runtime/pdfPageTileSession.test.ts',
    'tests/unit/scripts/androidBundle.test.ts',
    'tests/unit/scripts/buildBrowserExtension.test.ts',
    'tests/unit/scripts/deployVercelPrivate.test.ts',
    'tests/unit/scripts/deployYandex.test.ts',
    'tests/unit/scripts/ensureWasmArtifacts.test.ts',
    'tests/unit/scripts/wasmImportContracts.test.ts',
    'tests/unit/scripts/wasmTransfer.test.ts',
    'tests/unit/scripts/webDeployAssets.test.ts',
]);

const STAGED_WASM_TEST_PROJECTS = Object.freeze([
    'integration-wasm',
    'native-integration',
    'unit-app',
    'unit-core',
    'unit-electron',
    'unit-scripts',
]);

/**
 * @param {string | undefined} mode
 * @param {readonly string[]} rest
 * @returns {string[]} arguments after the `vitest` command
 */
export function stagedWasmTestArguments(mode, rest) {
    if (mode === 'only') {
        return [
            ...STAGED_WASM_TEST_PROJECTS.flatMap((project) => ['--project', project]),
            ...rest,
            STAGED_WASM_TEST_DIRECTORY,
            ...STAGED_WASM_TESTS,
        ];
    }
    if (mode === 'without') {
        return [...rest];
    }
    throw new Error('Usage: staged-wasm-tests.mjs <without|only> [vitest arguments]');
}

const isDirectRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);

if (isDirectRun) {
    const [mode, ...rest] = process.argv.slice(2);
    const vitestArguments = stagedWasmTestArguments(mode, rest);
    if (mode === 'without') {
        writeUnstagedBrowserWasmMap(process.cwd());
    }
    const result = spawnSync('pnpm', ['exec', 'vitest', 'run', ...vitestArguments], {
        stdio: 'inherit',
        env: { ...process.env, ...(mode === 'without' ? { [WITHOUT_STAGED_WASM_ENV]: '1' } : {}) },
    });
    process.exitCode = result.status ?? 1;
}
