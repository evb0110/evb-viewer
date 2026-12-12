import { execFile } from 'child_process';
import { existsSync } from 'fs';
import { readFile, readdir, stat } from 'fs/promises';
import { basename, join } from 'path';
import { promisify } from 'util';
import { pathToFileURL } from 'url';
import { beforeAll, describe, expect, it } from 'vitest';
import { WORKER_BUNDLES } from '@electron-worker-bundles/electronWorkerBundles.js';
import type { Metafile } from 'esbuild';

const execFileAsync = promisify(execFile);

interface IDynamicCodeAnalysis {
    allowedIdioms: string[];
    violations: Array<{
        excerpt: string;
        kind: string;
    }>;
}

interface IWorkerDynamicCodePolicyModule {
    analyzeDynamicCodeConstruction: (content: string) => IDynamicCodeAnalysis;
}

const REPO_ROOT = join(import.meta.dirname, '..', '..', '..');

// Resolved from this file, not the working directory, so the suite behaves the
// same however the runner was launched.
const { analyzeDynamicCodeConstruction } = (await import(
    pathToFileURL(join(REPO_ROOT, 'scripts/lib/worker-dynamic-code-policy.mjs')).href
)) as IWorkerDynamicCodePolicyModule;

const DIST_DIR = join(REPO_ROOT, 'dist-electron');
const MAIN_METAFILE = 'main.meta.json';
const PRELOAD_METAFILE = 'preload.meta.json';
const PDF_SEARCH_METAFILE = 'pdf-search-worker.meta.json';
const SOURCE_ROOTS = [
    join(REPO_ROOT, 'electron'),
    join(REPO_ROOT, 'packages', 'contracts'),
    join(REPO_ROOT, 'packages', 'electron-worker-bundles'),
    join(REPO_ROOT, 'packages', 'i18n-app'),
    join(REPO_ROOT, 'packages', 'i18n-core'),
    join(REPO_ROOT, 'packages', 'node-runtime'),
    join(REPO_ROOT, 'packages', 'pdf-core'),
    join(REPO_ROOT, 'packages', 'wasm-runtime'),
];

interface IBundleCheck {
    file: string;
}

interface IElectronBundleMetafileFixture {
    metafile: Metafile;
    outputs: TMetafileOutputMap;
    emittedOutputFiles: string[];
    mainEntryOutput: string;
    initialMainOutputClosure: Set<string>;
}

type TMetafileOutputMap = Metafile['outputs'];
type TMetafileImportKind = Metafile['outputs'][string]['imports'][number]['kind'];

const MAIN_BUNDLE_CHECK: IBundleCheck = {
    file: 'main.js',
};

const PRELOAD_BUNDLE_CHECK: IBundleCheck = {
    file: 'preload.cjs',
};

const BUNDLE_CHECKS: IBundleCheck[] = [
    MAIN_BUNDLE_CHECK,
    PRELOAD_BUNDLE_CHECK,
    ...WORKER_BUNDLES.map((bundle) => ({
        file: bundle.fileName,
    })),
];
const BASE_BUILD_OUTPUT_FILES = [...BUNDLE_CHECKS.map((check) => check.file), MAIN_METAFILE, PRELOAD_METAFILE, PDF_SEARCH_METAFILE];
const MAIN_FORBIDDEN_EAGER_INPUT_SUBSTRINGS = [
    '/node_modules/@anthropic-ai/claude-agent-sdk/',
    '/node_modules/@sentry/core/',
    '/node_modules/electron-updater/',
    '/electron/native-tools/runNativeCommand.ts',
    '/electron/updates/checkMacCodeSignature.ts',
    '/electron/features/agent/mcpServer.ts',
    '/electron/features/documents/documentsMainBindings.ts',
    '/electron/features/djvu/',
    '/electron/features/ocr/',
    '/electron/features/search/',
    '/packages/i18n-app/messages/de.ts',
    '/packages/i18n-app/messages/es.ts',
    '/packages/i18n-app/messages/fr.ts',
    '/packages/i18n-app/messages/it.ts',
    '/packages/i18n-app/messages/nl.ts',
    '/packages/i18n-app/messages/pt.ts',
    '/packages/i18n-app/messages/ptBr.ts',
    '/packages/i18n-app/messages/ru.ts',
];
const MAIN_FORBIDDEN_CLOSURE_INPUT_SUBSTRINGS = [
    '/electron/utils/desktopEngineHost.ts',
    '/electron/features/scan-cleanup/engine/scanCleanupEngineHostAdapter.ts',
    '/electron/native-tools/pdfImageCombineHostAdapter.ts',
    '/packages/wasm-runtime/nativeWasmTool.ts',
];

let latestSourceMtimeMs = 0;
let mainBundleFixture: IElectronBundleMetafileFixture;

const WORKER_BUNDLE_FILES = new Set(WORKER_BUNDLES.map((bundle) => bundle.fileName));
const ELECTRON_FREE_WORKER_BUNDLE_FILES = new Set(
    WORKER_BUNDLES
        // The utility process hosts and engine threads run outside Electron main.
        .filter(
            (bundle) =>
                bundle.id === 'desktop-engine-host' ||
                bundle.id === 'pdf-search' ||
                bundle.id === 'pdf-text' ||
                bundle.id === 'pdf-image-combine-staged-host' ||
                bundle.id === 'pdf-image-combine-prepare' ||
                bundle.id === 'djvu-engine' ||
                bundle.id === 'ocr-engine-host' ||
                bundle.id === 'ocr-engine',
        )
        .map((bundle) => bundle.fileName),
);
// Preload binds platform features from their schema-free transport rows; main owns every validator.
const PRELOAD_FORBIDDEN_INPUT_PATTERN = /\/valibot\/|PlatformFeature(?:Schemas)?\.ts$|\/platformFeature\.ts$/;
const STATIC_ELECTRON_IMPORT_PATTERN =
    /\bimport\s*(?:\{[^}]*\}|\*\s*as\s+\w+|[\w$]+(?:\s*,\s*(?:\{[^}]*\}|\*\s*as\s+\w+))?)\s*from\s*["']electron["']|\bimport\s*["']electron["']/;
const CJS_ELECTRON_REQUIRE_PATTERN = /\brequire\(\s*["']electron["']\s*\)/;

function shouldTrackSourceFile(fileName: string) {
    return (
        fileName.endsWith('.ts') ||
        fileName.endsWith('.d.ts') ||
        fileName.endsWith('.js') ||
        fileName.endsWith('.mjs') ||
        fileName.endsWith('.cjs')
    );
}

async function collectSourceFiles(dirPath: string): Promise<string[]> {
    const entries = await readdir(dirPath, { withFileTypes: true });
    const files: string[] = [];

    for (const entry of entries) {
        const entryPath = join(dirPath, entry.name);
        if (entry.isDirectory()) {
            files.push(...(await collectSourceFiles(entryPath)));
            continue;
        }
        if (entry.isFile() && shouldTrackSourceFile(entry.name)) {
            files.push(entryPath);
        }
    }

    return files;
}

async function getLatestSourceMtimeMs() {
    const sourceFiles = (await Promise.all(SOURCE_ROOTS.map(collectSourceFiles))).flat();
    const freshnessReferenceFiles = [...sourceFiles, join(REPO_ROOT, 'package.json'), join(REPO_ROOT, 'scripts', 'build-electron.mjs')];

    let newestMtimeMs = 0;
    for (const sourceFile of freshnessReferenceFiles) {
        const sourceStat = await stat(sourceFile);
        newestMtimeMs = Math.max(newestMtimeMs, sourceStat.mtimeMs);
    }

    return newestMtimeMs;
}

function normalizeMetafilePath(filePath: string) {
    return filePath.replaceAll('\\', '/');
}

function getDistOutputFile(outputPath: string) {
    const normalizedPath = normalizeMetafilePath(outputPath);
    const distPrefix = 'dist-electron/';
    if (!normalizedPath.startsWith(distPrefix)) {
        throw new Error(`Main metafile output is outside dist-electron: ${outputPath}`);
    }
    const outputFile = normalizedPath.slice(distPrefix.length);
    if (basename(outputFile) !== outputFile) {
        throw new Error(`Main metafile output must remain in the dist-electron root: ${outputPath}`);
    }
    return outputFile;
}

function collectOutputClosure(outputs: TMetafileOutputMap, entryOutput: string, includeImport: (kind: TMetafileImportKind) => boolean) {
    const closure = new Set<string>();
    const pending = [entryOutput];
    while (pending.length > 0) {
        const outputPath = pending.pop()!;
        if (closure.has(outputPath)) {
            continue;
        }
        closure.add(outputPath);
        const output = outputs[outputPath];
        if (!output) {
            throw new Error(`Main metafile references missing output: ${outputPath}`);
        }
        for (const imported of output.imports) {
            if (!imported.external && includeImport(imported.kind)) {
                pending.push(imported.path);
            }
        }
    }
    return closure;
}

async function loadMainBundleFixture(): Promise<IElectronBundleMetafileFixture> {
    const metafile = JSON.parse(await readFile(join(DIST_DIR, MAIN_METAFILE), 'utf8')) as Metafile;
    const outputs = metafile.outputs;
    const emittedOutputPaths = Object.keys(outputs).filter((outputPath) => outputPath.endsWith('.js'));
    const emittedOutputFiles = emittedOutputPaths.map(getDistOutputFile);
    const mainEntryOutput = emittedOutputPaths.find((outputPath) => {
        const entryPoint = outputs[outputPath]?.entryPoint;
        return entryPoint && normalizeMetafilePath(entryPoint) === 'electron/main.ts';
    });
    if (!mainEntryOutput) {
        throw new Error('main.meta.json does not identify the electron/main.ts entry output');
    }
    const mainBootstrapOutput = outputs[mainEntryOutput]?.imports.find(
        (imported) =>
            !imported.external &&
            imported.kind === 'dynamic-import' &&
            Object.keys(outputs[imported.path]?.inputs ?? {}).some(
                (inputPath) => normalizeMetafilePath(inputPath) === 'electron/bootstrap/mainProcess.ts',
            ),
    )?.path;
    const initialMainOutputClosure = collectOutputClosure(outputs, mainEntryOutput, (kind) => kind !== 'dynamic-import');
    if (mainBootstrapOutput) {
        for (const outputPath of collectOutputClosure(outputs, mainBootstrapOutput, (kind) => kind !== 'dynamic-import')) {
            initialMainOutputClosure.add(outputPath);
        }
    }
    return {
        metafile,
        outputs,
        emittedOutputFiles,
        mainEntryOutput,
        initialMainOutputClosure,
    };
}

async function getBuildOutputFiles() {
    if (!existsSync(join(DIST_DIR, MAIN_METAFILE))) {
        return BASE_BUILD_OUTPUT_FILES;
    }
    const fixture = await loadMainBundleFixture();
    return [...BASE_BUILD_OUTPUT_FILES, ...fixture.emittedOutputFiles];
}

function collectOutputInputs(outputs: TMetafileOutputMap, outputPaths: Iterable<string>) {
    const inputPaths = new Set<string>();
    for (const outputPath of outputPaths) {
        const output = outputs[outputPath];
        if (!output) {
            throw new Error(`Missing output while collecting inputs: ${outputPath}`);
        }
        for (const inputPath of Object.keys(output.inputs)) {
            inputPaths.add(`/${normalizeMetafilePath(inputPath)}`);
        }
    }
    return inputPaths;
}

async function rebuildElectronBundlesIfStale() {
    latestSourceMtimeMs = await getLatestSourceMtimeMs();

    const staleBundleFiles: string[] = [];
    for (const outputFile of await getBuildOutputFiles()) {
        const outputPath = join(DIST_DIR, outputFile);
        if (!existsSync(outputPath)) {
            staleBundleFiles.push(outputFile);
            continue;
        }

        const outputStat = await stat(outputPath);
        if (outputStat.mtimeMs < latestSourceMtimeMs) {
            staleBundleFiles.push(outputFile);
        }
    }

    if (staleBundleFiles.length === 0) {
        return;
    }

    const pnpmCommand = process.platform === 'win32' ? 'pnpm.cmd' : 'pnpm';
    await execFileAsync(pnpmCommand, ['run', 'build:electron'], {
        cwd: REPO_ROOT,
        env: process.env,
    });

    for (const outputFile of await getBuildOutputFiles()) {
        const outputPath = join(DIST_DIR, outputFile);
        if (!existsSync(outputPath)) {
            throw new Error(`${outputFile} not found after "pnpm run build:electron"`);
        }

        const outputStat = await stat(outputPath);
        if (outputStat.mtimeMs < latestSourceMtimeMs) {
            throw new Error(`${outputFile} is still stale after "pnpm run build:electron"`);
        }
    }
}

describe('Electron bundle static integrity', () => {
    beforeAll(async () => {
        await rebuildElectronBundlesIfStale();
        mainBundleFixture = await loadMainBundleFixture();
    }, 180_000);

    for (const check of BUNDLE_CHECKS.filter((bundle) => WORKER_BUNDLE_FILES.has(bundle.file))) {
        describe(check.file, () => {
            const bundlePath = join(DIST_DIR, check.file);

            it('has no bare eval or Function construction call site outside the vendored allowlist', async () => {
                if (!existsSync(bundlePath)) {
                    throw new Error(`${check.file} not found — run "pnpm run build:electron"`);
                }
                const content = await readFile(bundlePath, 'utf-8');
                const { violations } = analyzeDynamicCodeConstruction(content);

                expect(
                    violations.map(({ excerpt, kind }) => `${kind} — ${excerpt}`),
                    `${check.file} contains a bare or explicitly prefixed eval/Function call site ` +
                        'outside the vendored allowlist. This is a textual tripwire over this bundle ' +
                        'only, not a proof that the bundle constructs no code at runtime.',
                ).toEqual([]);
            });

            if (ELECTRON_FREE_WORKER_BUNDLE_FILES.has(check.file)) {
                it('does not statically import Electron runtime APIs', async () => {
                    if (!existsSync(bundlePath)) {
                        throw new Error(`${check.file} not found — run "pnpm run build:electron"`);
                    }
                    const content = await readFile(bundlePath, 'utf-8');
                    expect(
                        STATIC_ELECTRON_IMPORT_PATTERN.test(content) || CJS_ELECTRON_REQUIRE_PATTERN.test(content),
                        `${check.file} must not statically import "electron"; workers cannot rely on Electron main-process exports`,
                    ).toBe(false);
                });
            }
        });
    }

    describe('preload.cjs', () => {
        it('imports no validator or schema-bearing platform contract', async () => {
            const metafile = JSON.parse(await readFile(join(DIST_DIR, PRELOAD_METAFILE), 'utf8')) as Metafile;
            const inputs = Object.keys(metafile.inputs).map(normalizeMetafilePath);
            expect(inputs.filter((inputPath) => PRELOAD_FORBIDDEN_INPUT_PATTERN.test(inputPath))).toEqual([]);
            expect(inputs).toContain('packages/contracts/platformFeatureTransport.ts');
        });
    });

    describe('split ESM main graph', () => {
        it('resolves every relative static and dynamic chunk import', () => {
            const chunkImportKinds = new Set<TMetafileImportKind>(['dynamic-import', 'import-statement']);
            for (const [outputPath, output] of Object.entries(mainBundleFixture.outputs)) {
                for (const imported of output.imports) {
                    if (imported.external || !chunkImportKinds.has(imported.kind)) {
                        continue;
                    }
                    expect(
                        mainBundleFixture.outputs[imported.path],
                        `${outputPath} has an unresolved ${imported.kind} of ${imported.path}`,
                    ).toBeDefined();
                    expect(
                        existsSync(join(REPO_ROOT, imported.path)),
                        `${outputPath} imports a missing emitted file ${imported.path}`,
                    ).toBe(true);
                }
            }
        });

        it('defers heavy non-boot modules, diagnostics SDK, assistant/MCP, and non-English locales', () => {
            const initialInputs = collectOutputInputs(mainBundleFixture.outputs, mainBundleFixture.initialMainOutputClosure);
            const deferredOutputPaths = Object.keys(mainBundleFixture.outputs).filter(
                (outputPath) => !mainBundleFixture.initialMainOutputClosure.has(outputPath),
            );
            const deferredInputs = collectOutputInputs(mainBundleFixture.outputs, deferredOutputPaths);

            for (const forbiddenInput of MAIN_FORBIDDEN_EAGER_INPUT_SUBSTRINGS) {
                expect(
                    [...initialInputs].some((inputPath) => inputPath.includes(forbiddenInput)),
                    `initial main closure must not contain ${forbiddenInput}`,
                ).toBe(false);
                expect(
                    [...deferredInputs].some((inputPath) => inputPath.includes(forbiddenInput)),
                    `deferred main outputs must retain ${forbiddenInput}`,
                ).toBe(true);
            }

            // S-8: root package.json is replaced by build-time __EVB_APP_VERSION__ and valibot is deduplicated.
            expect([...initialInputs].some((inputPath) => inputPath === '/package.json')).toBe(false);
            const allMainInputs = Object.keys(mainBundleFixture.metafile.inputs).map((inputPath) => `/${normalizeMetafilePath(inputPath)}`);
            for (const forbiddenClosureInput of MAIN_FORBIDDEN_CLOSURE_INPUT_SUBSTRINGS) {
                expect(
                    allMainInputs.some((inputPath) => inputPath.includes(forbiddenClosureInput)),
                    `main metafile closure must never include ${forbiddenClosureInput}`,
                ).toBe(false);
            }
            const valibotInputs = Object.keys(mainBundleFixture.metafile.inputs).filter((inputPath) =>
                normalizeMetafilePath(inputPath).includes('/valibot/dist/index.'),
            );
            expect(valibotInputs.length).toBeLessThanOrEqual(1);
        });

        it('keeps nativeWasmTool.ts inside pdf-search-worker.js', async () => {
            const searchMetafile = JSON.parse(await readFile(join(DIST_DIR, PDF_SEARCH_METAFILE), 'utf8')) as Metafile;
            const searchInputs = Object.keys(searchMetafile.inputs).map((inputPath) => `/${normalizeMetafilePath(inputPath)}`);
            expect(
                searchInputs.some((inputPath) => inputPath.includes('/packages/wasm-runtime/nativeWasmTool.ts')),
                'pdf-search-worker.js must bundle /packages/wasm-runtime/nativeWasmTool.ts',
            ).toBe(true);
        });
    });
});
