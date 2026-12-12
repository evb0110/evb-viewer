import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { copyFile, mkdir, mkdtemp, readFile, realpath, rm, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import esbuild from 'esbuild';
import { PDFDocument, PDFHexString, PDFName, StandardFonts, beginText, endText, moveText, setFontAndSize, showText } from 'pdf-lib';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { readDesktopWasmPins } from '@scripts/desktopWasmManifest.mjs';
import { buildElectronExecutablePath, sanitizeElectronLaunchEnv } from '@scripts/electron-run/electronRunLaunchConfig';
import { buildNonEmbeddedCjkSearchFixtureBytes, NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY } from '@tests/e2e/electron/helpers/fixtures';

// Packaged search and OCR probing read page text, OCR probes, and painted-text
// boxes through the Rust `evb-pdf-page-ops.wasm` module unpacked beside
// `app.asar`, driven by the unpacked `pdf-text-worker.js` bundle while Finder
// starts the app with cwd `/`. This builds that layout for real (an
// @electron/asar archive holding ZERO PDF.js assets, paired with verified
// `app.asar.unpacked/nuxt-output/public/wasm/evb-pdf-page-ops.wasm`) and runs
// the real owner and worker under the repository's Electron binary from a
// working directory that holds no app or WASM files.

// The `@electron` source alias would shadow this package name in an import.
const { createPackage, listPackage } = createRequire(import.meta.url)('@electron/asar') as typeof import('@electron/asar');
const REPO_ROOT = join(import.meta.dirname, '..', '..', '..');
const HARNESS_ENTRY = join(import.meta.dirname, 'pdfTextPackagedAsarHarness.ts');
const HARNESS_BUNDLE_NAME = 'pdf-text-packaged-asar-harness.mjs';
const PDF_TEXT_WORKER = 'pdf-text-worker.js';
const PDF_PAGE_OPS_WASM = 'evb-pdf-page-ops.wasm';
const STAGED_PAGE_OPS_WASM = join(REPO_ROOT, 'public', 'wasm', PDF_PAGE_OPS_WASM);
const FOREIGN_RTL_FIXTURE = join(REPO_ROOT, 'tests', 'fixtures', 'browser', 'search', 'foreign-rtl.pdf');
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
    pageOpsWasmPath?: string | null;
    workerPath?: string;
    observedPdfjsAssetRoots?: unknown[];
    textPages?: Array<{ pageNumber: number; text: string }>;
    cmapPages?: Array<{ pageNumber: number; text: string }>;
    cjkPages?: Array<{ pageNumber: number; text: string }>;
    rtlPages?: Array<{ pageNumber: number; text: string }>;
    probe?: { entries: Array<[number, { status: string; text?: string; message?: string }]>; warnings: string[] };
    appendedBoxCount?: number;
    missingModulePathError?: string | null;
    corruptModulePathError?: string | null;
    wrongShaPinError?: string | null;
}

let workRoot = '';
let textPdfPath = '';
let cjkPdfPath = '';
let cmapPdfPath = '';
let rtlPdfPath = '';

async function writeLatinTextPdf(path: string) {
    const doc = await PDFDocument.create();
    const font = await doc.embedFont(StandardFonts.Helvetica);
    doc.addPage([612, 792]).drawText(LATIN_TEXT, { x: 72, y: 700, size: 24, font });
    await writeFile(path, await doc.save());
}

/**
 * Builds a two-page PDF whose second page encodes CJK text using a Type0
 * `Identity-H` font and an embedded `/ToUnicode` CMap stream, decoded purely by
 * Rust `evb-pdf-page-ops.wasm` with no external PDF.js CMap files.
 */
async function writeCjkToUnicodePdf(path: string, query: string) {
    const doc = await PDFDocument.create();
    const latinFont = await doc.embedFont(StandardFonts.Helvetica);
    doc.addPage([612, 792]).drawText('Latin page before the CJK page', { x: 70, y: 700, size: 20, font: latinFont });
    const characters = Array.from(query);
    const bfcharLines = characters
        .map(
            (character, index) =>
                `<${(index + 1).toString(16).padStart(4, '0')}> <${character.codePointAt(0)!.toString(16).padStart(4, '0')}>`,
        )
        .join('\n');
    const cmap = [
        '/CIDInit /ProcSet findresource begin',
        '12 dict begin begincmap',
        '/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def',
        '/CMapName /Adobe-Identity-UCS def',
        '/CMapType 2 def',
        '1 begincodespacerange',
        '<0000> <FFFF>',
        'endcodespacerange',
        `${characters.length} beginbfchar`,
        bfcharLines,
        'endbfchar',
        'endcmap CMapName currentdict /CMap defineresource pop end end',
    ].join('\n');
    const toUnicode = doc.context.register(doc.context.flateStream(cmap));
    const descendant = doc.context.obj({
        Type: 'Font',
        Subtype: 'CIDFontType2',
        BaseFont: 'NotoSansCJKsc-Regular',
        CIDSystemInfo: { Registry: 'Adobe', Ordering: 'Identity', Supplement: 0 },
        DW: 1000,
    });
    const cjkFont = doc.context.register(
        doc.context.obj({
            Type: 'Font',
            Subtype: 'Type0',
            BaseFont: 'NotoSansCJKsc-Regular',
            Encoding: 'Identity-H',
            DescendantFonts: [doc.context.register(descendant)],
            ToUnicode: toUnicode,
        }),
    );
    const cjkPage = doc.addPage([612, 792]);
    cjkPage.node.setFontDictionary(PDFName.of('FCjk'), cjkFont);
    cjkPage.pushOperators(
        beginText(),
        setFontAndSize('FCjk', 36),
        moveText(72, 700),
        showText(PDFHexString.of(characters.map((_, index) => (index + 1).toString(16).padStart(4, '0')).join(''))),
        endText(),
    );
    await writeFile(path, await doc.save());
}

/** Builds `<root>/Resources/app.asar` (+ `.unpacked`) with zero PDF.js assets. */
async function buildPackagedResources(root: string, options: { wasmMode?: 'valid' | 'missing' | 'corrupt' } = {}) {
    const wasmMode = options.wasmMode ?? 'valid';
    const staging = join(root, 'staging');
    await mkdir(join(staging, 'dist-electron'), { recursive: true });
    await copyFile(join(workRoot, HARNESS_BUNDLE_NAME), join(staging, 'dist-electron', HARNESS_BUNDLE_NAME));

    const resourcesPath = join(root, 'Resources');
    const asarPath = join(resourcesPath, 'app.asar');
    const unpackedDistElectron = join(resourcesPath, 'app.asar.unpacked', 'dist-electron');
    await mkdir(unpackedDistElectron, { recursive: true });
    await createPackage(staging, asarPath);
    await copyFile(join(REPO_ROOT, 'dist-electron', PDF_TEXT_WORKER), join(unpackedDistElectron, PDF_TEXT_WORKER));
    await copyFile(join(REPO_ROOT, 'dist-electron', 'package.json'), join(unpackedDistElectron, 'package.json'));

    if (wasmMode !== 'missing') {
        const unpackedWasmDir = join(resourcesPath, 'app.asar.unpacked', 'nuxt-output', 'public', 'wasm');
        await mkdir(unpackedWasmDir, { recursive: true });
        const targetWasmPath = join(unpackedWasmDir, PDF_PAGE_OPS_WASM);
        if (wasmMode === 'valid') {
            await copyFile(STAGED_PAGE_OPS_WASM, targetWasmPath);
        } else {
            await writeFile(targetWasmPath, Buffer.from('corrupt packaged wasm module', 'utf8'));
        }
    }

    await rm(staging, { recursive: true, force: true });

    const asarEntries = listPackage(asarPath, { isPack: false }).map((entry) => entry.replaceAll('\\', '/'));
    expect(asarEntries.some((entry) => /\/pdf(?:\/|$)|pdfjs/iu.test(entry))).toBe(false);
    expect(existsSync(join(resourcesPath, 'app.asar.unpacked', 'nuxt-output', 'public', 'pdf'))).toBe(false);
    return resourcesPath;
}

async function runHarness(
    resourcesPath: string,
    cwd: string,
    pdfs: { textPdfPath?: string; cjkPdfPath?: string; cmapPdfPath?: string; rtlPdfPath?: string; runNegativeControls?: boolean },
) {
    const runDir = await mkdtemp(join(workRoot, 'run-'));
    const inputPath = join(runDir, 'input.json');
    const outputPath = join(runDir, 'output.json');
    await writeFile(inputPath, JSON.stringify({ resourcesPath, outputPath, ...pdfs }));
    const env = sanitizeElectronLaunchEnv(process.env);
    // Keep test-only shims and host-level WASM overrides out of the packaged ASAR run.
    delete env.VITEST;
    delete env.NODE_ENV;
    delete env.EVB_PDF_PAGE_OPS_PATH;
    const run = spawnSync(
        buildElectronExecutablePath({ rootDir: REPO_ROOT }),
        [join(resourcesPath, 'app.asar', 'dist-electron', HARNESS_BUNDLE_NAME), inputPath],
        {
            cwd,
            env: { ...env, ELECTRON_RUN_AS_NODE: '1' },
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
    const desktopWasmPins = readDesktopWasmPins(REPO_ROOT);
    const expectedPageOpsSha = desktopWasmPins['page-ops'];
    expect(expectedPageOpsSha).toMatch(/^[0-9a-f]{64}$/u);
    const actualPageOpsSha = createHash('sha256')
        .update(await readFile(STAGED_PAGE_OPS_WASM))
        .digest('hex');
    expect(actualPageOpsSha).toBe(expectedPageOpsSha);

    workRoot = await realpath(await mkdtemp(join(tmpdir(), 'evb-pdf-text-packaged-asar-')));
    textPdfPath = join(workRoot, 'latin-text.pdf');
    cjkPdfPath = join(workRoot, 'cjk-tounicode.pdf');
    cmapPdfPath = join(workRoot, 'cjk-unigb.pdf');
    rtlPdfPath = join(workRoot, 'foreign-rtl.pdf');
    await Promise.all([
        writeLatinTextPdf(textPdfPath),
        writeCjkToUnicodePdf(cjkPdfPath, NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY),
        writeFile(cmapPdfPath, await buildNonEmbeddedCjkSearchFixtureBytes()),
        copyFile(FOREIGN_RTL_FIXTURE, rtlPdfPath),
        esbuild.build({
            entryPoints: [HARNESS_ENTRY],
            bundle: true,
            platform: 'node',
            format: 'esm',
            outfile: join(workRoot, HARNESS_BUNDLE_NAME),
            tsconfig: join(REPO_ROOT, 'tsconfig.base.json'),
            define: { __EVB_DESKTOP_WASM_SHA256__: JSON.stringify(desktopWasmPins) },
            logLevel: 'error',
            plugins: [
                {
                    name: 'packaged-electron-stub',
                    setup(build) {
                        build.onResolve({ filter: /^electron$/ }, () => ({ path: 'electron', namespace: 'packaged-electron-stub' }));
                        build.onLoad({ filter: /.*/, namespace: 'packaged-electron-stub' }, () => ({ contents: ELECTRON_STUB, loader: 'js' }));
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
        await rm(workRoot, { recursive: true, force: true });
    }
});

describe('packaged Rust pdf-text worker in a real app.asar', () => {
    const cwdCases = [
        { name: 'an empty directory', posixOnly: false },
        { name: '/ (Finder and desktop launchers)', posixOnly: true },
    ] as const;

    for (const cwdCase of cwdCases) {
        it.skipIf(cwdCase.posixOnly && process.platform === 'win32')(
            `extracts Latin, CJK ToUnicode and UniGB, RTL fixture text, OCR probes and painted boxes from unpacked evb-pdf-page-ops.wasm with zero PDF.js assets and cwd ${cwdCase.name}`,
            async () => {
                const root = await mkdtemp(join(workRoot, 'packaged-'));
                const resourcesPath = await buildPackagedResources(root);
                let cwd = '/';
                if (!cwdCase.posixOnly) {
                    cwd = join(root, 'launch-cwd');
                    await mkdir(cwd);
                }

                const report = await runHarness(resourcesPath, cwd, {
                    textPdfPath,
                    cjkPdfPath,
                    cmapPdfPath,
                    rtlPdfPath,
                    runNegativeControls: true,
                });

                expect(report.error).toBeUndefined();
                expect(report.cwd).toBe(await realpath(cwd));
                expect(report.bundleDir).toBe(join(resourcesPath, 'app.asar', 'dist-electron'));
                expect(report.pageOpsWasmPath).toBe(
                    join(resourcesPath, 'app.asar.unpacked', 'nuxt-output', 'public', 'wasm', PDF_PAGE_OPS_WASM),
                );
                expect(report.workerPath).toBe(join(resourcesPath, 'app.asar.unpacked', 'dist-electron', PDF_TEXT_WORKER));
                expect(report.observedPdfjsAssetRoots).toEqual([]);

                expect(report.textPages).toHaveLength(1);
                expect(report.textPages?.[0]?.text).toContain(LATIN_TEXT);
                expect(report.probe?.warnings).toEqual([]);
                expect(report.probe?.entries).toEqual([[1, { status: 'available', text: expect.stringContaining(LATIN_TEXT) }]]);
                expect(report.appendedBoxCount).toBeGreaterThan(0);

                expect(report.cmapPages?.map((page) => page.pageNumber)).toEqual([1, 2]);
                expect(report.cmapPages?.[1]?.text.replace(/\s+/gu, '')).toContain(NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY);
                expect(report.cjkPages?.map((page) => page.pageNumber)).toEqual([1, 2]);
                expect(report.cjkPages?.[1]?.text.replace(/\s+/gu, '')).toContain(NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY);

                expect(report.rtlPages).toEqual([
                    { pageNumber: 1, text: 'السلام عليكم\nاللغة العربية جميلة' },
                    { pageNumber: 2, text: 'הַקְדְשָה וְהַטְהֶרֶה' },
                ]);

                // Explicit missing, corrupt, and digest-mismatched modules must fail closed inside the worker.
                expect(report.missingModulePathError).toMatch(/ENOENT|no such file/iu);
                expect(report.corruptModulePathError).toMatch(/WASM integrity check failed for page-ops: SHA-256 mismatch/u);
                expect(report.wrongShaPinError).toMatch(
                    /WASM integrity check failed for page-ops: explicit SHA-256 disagrees with the embedded manifest/u,
                );
            },
        );
    }

    it('fails explicitly without escaping app.asar when packaged evb-pdf-page-ops.wasm is missing', async () => {
        const root = await mkdtemp(join(workRoot, 'missing-wasm-'));
        const resourcesPath = await buildPackagedResources(root, { wasmMode: 'missing' });
        const cwd = join(root, 'launch-cwd');
        await mkdir(cwd);

        const report = await runHarness(resourcesPath, cwd, { textPdfPath, cjkPdfPath, cmapPdfPath, rtlPdfPath });

        expect(report.pageOpsWasmPath).toBeNull();
        expect(report.error).toMatch(/evb-pdf-page-ops\.wasm was not found/u);
        expect(report.observedPdfjsAssetRoots).toEqual([]);
        expect(report.textPages).toBeUndefined();
        expect(report.cjkPages).toBeUndefined();
        expect(report.cmapPages).toBeUndefined();
        expect(report.rtlPages).toBeUndefined();
    });

    it('fails closed when packaged evb-pdf-page-ops.wasm in app.asar.unpacked is corrupt', async () => {
        const root = await mkdtemp(join(workRoot, 'corrupt-wasm-'));
        const resourcesPath = await buildPackagedResources(root, { wasmMode: 'corrupt' });
        const cwd = join(root, 'launch-cwd');
        await mkdir(cwd);

        const report = await runHarness(resourcesPath, cwd, { textPdfPath, cjkPdfPath, cmapPdfPath, rtlPdfPath });

        expect(report.pageOpsWasmPath).toBe(join(resourcesPath, 'app.asar.unpacked', 'nuxt-output', 'public', 'wasm', PDF_PAGE_OPS_WASM));
        expect(report.error).toMatch(/WASM integrity check failed for page-ops: SHA-256 mismatch/u);
        expect(report.observedPdfjsAssetRoots).toEqual([]);
        expect(report.textPages).toBeUndefined();
        expect(report.cjkPages).toBeUndefined();
        expect(report.cmapPages).toBeUndefined();
        expect(report.rtlPages).toBeUndefined();
    });
});
