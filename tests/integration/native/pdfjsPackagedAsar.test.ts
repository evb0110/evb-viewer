import {execFileSync, spawnSync} from 'node:child_process';
import {existsSync, readFileSync} from 'node:fs';
import {copyFile, cp, mkdir, mkdtemp, readFile, realpath, rm, writeFile} from 'node:fs/promises';
import {createRequire} from 'node:module';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import esbuild from 'esbuild';
import {PDFDocument, StandardFonts} from 'pdf-lib';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {readDesktopWasmPins} from '@scripts/desktopWasmManifest.mjs';
import {buildElectronExecutablePath, sanitizeElectronLaunchEnv} from '@scripts/electron-run/electronRunLaunchConfig';
import {buildNonEmbeddedCjkSearchFixtureBytes, NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY} from '@tests/e2e/electron/helpers/fixtures';

// Packaged search and OCR probing read PDF.js fonts, CMaps, Wasm and ICC
// profiles from inside app.asar, from a worker bundle in app.asar.unpacked,
// while Finder starts the app with cwd `/`. This builds that layout for real
// (an @electron/asar archive holding only `assets.json` and the active
// snapshot, as scripts/package-pdfjs.cjs packs it) and runs the real owner and
// worker under the repository's Electron binary from a working directory that
// holds no PDF.js files.

// The `@electron` source alias would shadow this package name in an import.
const {createPackage} = createRequire(import.meta.url)('@electron/asar') as typeof import('@electron/asar');
const REPO_ROOT = join(import.meta.dirname, '..', '..', '..');
const HARNESS_ENTRY = join(import.meta.dirname, 'pdfjsPackagedAsarHarness.ts');
const HARNESS_BUNDLE_NAME = 'pdfjs-packaged-asar-harness.mjs';
const PDF_TEXT_WORKER = 'pdf-text-worker.js';
const LATIN_TEXT = 'Harbor lantern signal';
const ELECTRON_STUB = `
    export const app = {isPackaged: true};
    export const BrowserWindow = {getAllWindows: () => []};
    export default {app, BrowserWindow};
`;

interface IHarnessReport {
    cwd: string;
    bundleDir?: string;
    error?: string;
    snapshot?: {baseDir: string; assetRoot: string; snapshotId: string; version: string};
    workerPath?: string;
    textPages?: Array<{pageNumber: number; text: string}>;
    cjkPages?: Array<{pageNumber: number; text: string}>;
    probe?: {entries: Array<[number, {status: string; text?: string; message?: string}]>; warnings: string[]};
    packagedPdfDirAsRootError?: string | null;
    missingRootError?: string | null;
}

const activeSnapshotId = (JSON.parse(readFileSync(join(REPO_ROOT, 'public', 'pdf', 'assets.json'), 'utf8')) as string[])[0]!;
let workRoot = '';
let textPdfPath = '';
let cjkPdfPath = '';

async function writeLatinTextPdf(path: string) {
    const doc = await PDFDocument.create();
    const font = await doc.embedFont(StandardFonts.Helvetica);
    doc.addPage([612, 792]).drawText(LATIN_TEXT, {x: 72, y: 700, size: 24, font});
    await writeFile(path, await doc.save());
}

/** Builds `<root>/Resources/app.asar` (+ `.unpacked`) the way electron-builder lays out a packaged app. */
async function buildPackagedResources(root: string, options: {manifest?: string} = {}) {
    const staging = join(root, 'staging');
    const stagedPdf = join(staging, 'nuxt-output', 'public', 'pdf');
    await mkdir(join(staging, 'dist-electron'), {recursive: true});
    await cp(join(REPO_ROOT, 'public', 'pdf', activeSnapshotId), join(stagedPdf, activeSnapshotId), {recursive: true});
    await writeFile(join(stagedPdf, 'assets.json'), options.manifest ?? `${JSON.stringify([activeSnapshotId])}\n`);
    await copyFile(join(workRoot, HARNESS_BUNDLE_NAME), join(staging, 'dist-electron', HARNESS_BUNDLE_NAME));

    const resourcesPath = join(root, 'Resources');
    const unpackedDistElectron = join(resourcesPath, 'app.asar.unpacked', 'dist-electron');
    await mkdir(unpackedDistElectron, {recursive: true});
    await createPackage(staging, join(resourcesPath, 'app.asar'));
    await copyFile(join(REPO_ROOT, 'dist-electron', PDF_TEXT_WORKER), join(unpackedDistElectron, PDF_TEXT_WORKER));
    await copyFile(join(REPO_ROOT, 'dist-electron', 'package.json'), join(unpackedDistElectron, 'package.json'));
    await rm(staging, {recursive: true, force: true});
    return resourcesPath;
}

async function runHarness(resourcesPath: string, cwd: string, pdfs: {textPdfPath?: string; cjkPdfPath?: string}) {
    const runDir = await mkdtemp(join(workRoot, 'run-'));
    const inputPath = join(runDir, 'input.json');
    const outputPath = join(runDir, 'output.json');
    await writeFile(inputPath, JSON.stringify({resourcesPath, outputPath, ...pdfs}));
    const env = sanitizeElectronLaunchEnv(process.env);
    // Keep the search code's bounded test-only in-process fallback out of this run.
    delete env.VITEST;
    delete env.NODE_ENV;
    const run = spawnSync(
        buildElectronExecutablePath({rootDir: REPO_ROOT}),
        [join(resourcesPath, 'app.asar', 'dist-electron', HARNESS_BUNDLE_NAME), inputPath],
        {
            cwd,
            env: {...env, ELECTRON_RUN_AS_NODE: '1'},
            encoding: 'utf8',
            // spawnSync blocks Vitest's own timer, so the child needs its own hang bound.
            timeout: 90_000,
        },
    );
    expect(run.status, `${run.stdout}\n${run.stderr}`).toBe(0);
    return JSON.parse(await readFile(outputPath, 'utf8')) as IHarnessReport;
}

beforeAll(async () => {
    if (!existsSync(join(REPO_ROOT, 'dist-electron', PDF_TEXT_WORKER))) {
        execFileSync(process.platform === 'win32' ? 'pnpm.cmd' : 'pnpm', ['run', 'build:electron'], {
            cwd: REPO_ROOT,
            stdio: 'inherit',
        });
    }
    workRoot = await realpath(await mkdtemp(join(tmpdir(), 'evb-pdfjs-packaged-asar-')));
    textPdfPath = join(workRoot, 'latin-text.pdf');
    cjkPdfPath = join(workRoot, 'non-embedded-cjk.pdf');
    await Promise.all([
        writeLatinTextPdf(textPdfPath),
        buildNonEmbeddedCjkSearchFixtureBytes().then((bytes) => writeFile(cjkPdfPath, bytes)),
        esbuild.build({
            entryPoints: [HARNESS_ENTRY],
            bundle: true,
            platform: 'node',
            format: 'esm',
            outfile: join(workRoot, HARNESS_BUNDLE_NAME),
            tsconfig: join(REPO_ROOT, 'tsconfig.base.json'),
            define: {__EVB_DESKTOP_WASM_SHA256__: JSON.stringify(readDesktopWasmPins(REPO_ROOT))},
            logLevel: 'error',
            plugins: [
                {
                    name: 'packaged-electron-stub',
                    setup(build) {
                        build.onResolve({filter: /^electron$/}, () => ({path: 'electron', namespace: 'packaged-electron-stub'}));
                        build.onLoad({filter: /.*/, namespace: 'packaged-electron-stub'}, () => ({contents: ELECTRON_STUB, loader: 'js'}));
                    },
                },
            ],
            banner: {
                js: "import { createRequire as __evbCr } from 'node:module'; const require = __evbCr(import.meta.url);",
            },
        }),
    ]);
});

afterAll(async () => {
    if (workRoot) {
        await rm(workRoot, {recursive: true, force: true});
    }
});

describe('packaged PDF.js snapshot in a real app.asar', () => {
    const cwdCases = [
        {name: 'an empty directory', posixOnly: false},
        {name: '/ (Finder and desktop launchers)', posixOnly: true},
    ] as const;

    for (const cwdCase of cwdCases) {
        it.skipIf(cwdCase.posixOnly && process.platform === 'win32')(
            `reads search text, OCR probes and CJK CMaps from app.asar with cwd ${cwdCase.name}`,
            async () => {
                const root = await mkdtemp(join(workRoot, 'packaged-'));
                const resourcesPath = await buildPackagedResources(root);
                let cwd = '/';
                if (!cwdCase.posixOnly) {
                    cwd = join(root, 'launch-cwd');
                    await mkdir(cwd);
                }

                const report = await runHarness(resourcesPath, cwd, {textPdfPath, cjkPdfPath});

                expect(report.error).toBeUndefined();
                expect(report.cwd).toBe(await realpath(cwd));
                expect(report.bundleDir).toBe(join(resourcesPath, 'app.asar', 'dist-electron'));
                const baseDir = join(resourcesPath, 'app.asar', 'nuxt-output', 'public', 'pdf');
                expect(report.snapshot).toEqual({
                    baseDir,
                    assetRoot: join(baseDir, activeSnapshotId),
                    snapshotId: activeSnapshotId,
                    version: readFileSync(join(REPO_ROOT, 'public', 'pdf', activeSnapshotId, '.pdfjs-version'), 'utf8').trim(),
                });
                expect(report.workerPath).toBe(join(resourcesPath, 'app.asar.unpacked', 'dist-electron', PDF_TEXT_WORKER));

                expect(report.textPages).toHaveLength(1);
                expect(report.textPages?.[0]?.text).toContain(LATIN_TEXT);
                expect(report.probe?.warnings).toEqual([]);
                expect(report.probe?.entries).toEqual([[1, {status: 'available', text: expect.stringContaining(LATIN_TEXT)}]]);
                // The CJK page decodes only through the snapshot's packed UniGB-UCS2-H CMap.
                expect(report.cjkPages?.map((page) => page.pageNumber)).toEqual([1, 2]);
                expect(report.cjkPages?.[1]?.text.replace(/\s+/gu, '')).toContain(NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY);

                // The packaged pdf/ directory has no flat assets, and the worker never guesses one.
                expect(report.packagedPdfDirAsRootError).toMatch(/PDF\.js asset directory is missing/u);
                expect(report.missingRootError).toMatch(/no pdfjsAssetRoot/u);
            },
        );
    }

    it('fails before starting any worker when the packaged assets.json is broken', async () => {
        const root = await mkdtemp(join(workRoot, 'broken-manifest-'));
        const resourcesPath = await buildPackagedResources(root, {manifest: '{"broken": '});
        const cwd = join(root, 'launch-cwd');
        await mkdir(cwd);

        const report = await runHarness(resourcesPath, cwd, {textPdfPath, cjkPdfPath});

        expect(report.error).toMatch(/PDF\.js snapshot manifest is unreadable: .*app\.asar.nuxt-output.public.pdf.assets\.json/u);
        expect(report.snapshot).toBeUndefined();
        expect(report.textPages).toBeUndefined();
        expect(report.cjkPages).toBeUndefined();
    });
});
