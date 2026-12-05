import {execFile} from 'node:child_process';
import {existsSync} from 'node:fs';
import {chmod, mkdir, mkdtemp, rm, symlink, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {delimiter, join, resolve} from 'node:path';
import {promisify} from 'node:util';
import {degrees, PDFDocument, popGraphicsState, pushGraphicsState, setTextRenderingMode, StandardFonts, TextRenderingMode} from 'pdf-lib';
import {describe, expect, it} from 'vitest';
import {readPdfPageTexts, streamPdfPageTexts} from '@electron/features/search/pdfPageTexts';
import {runDesktopQpdfWasm} from '@electron/native-tools/qpdfWasmWorkerClient';
import {resolveCliNativeToolPath} from '@scripts/scanCleanupCliAdapters';
import {
    createProductEnvWithoutPopplerOracle,
    EXTERNAL_PDF_ORACLE_ENV_VARS,
    isBundledPopplerResourcePath,
    resolveExternalPdfOracle,
    type TExternalPdfOracleTool,
} from '@tests/helpers/externalPdfOracle';

const execFileAsync = promisify(execFile);
const nativeToolCommandTimeoutMs = 15_000;
const nativeToolContractTestTimeoutMs = nativeToolCommandTimeoutMs + 5_000;

describe('external PDF oracle resolver and product PATH isolation', () => {
    it.each(['pdftotext', 'pdftoppm', 'pdfimages', 'pdfinfo'] as const)(
        'resolves external %s from driver PATH without touching app resources',
        (tool) => {
            const resolved = resolveExternalPdfOracle(tool);
            expect(isBundledPopplerResourcePath(resolved)).toBe(false);
            expect(resolved).toMatch(new RegExp(`${tool}(?:\\.exe)?$`, 'iu'));
        },
    );

    it.each(['pdftotext', 'pdftoppm', 'pdfimages', 'pdfinfo'] as const)(
        'fails with a clear error naming %s env var when PATH has no Poppler and override is unset',
        (tool: TExternalPdfOracleTool) => {
            const envVar = EXTERNAL_PDF_ORACLE_ENV_VARS[tool];
            expect(() => resolveExternalPdfOracle(tool, {env: {PATH: ''}})).toThrow(new RegExp(envVar, 'u'));
        },
    );

    it('rejects explicit overrides and PATH entries pointing into app-bundled Poppler resources', async () => {
        const scratch = await mkdtemp(join(tmpdir(), 'evb-oracle-reject-bundled-'));
        try {
            const fakeBundledBin = join(scratch, 'resources', 'poppler', 'darwin-arm64', 'bin');
            const fakeMacOsNativeBin = join(scratch, 'Contents', 'MacOS', 'native-tools', 'poppler', 'darwin-arm64', 'bin');
            const fakeAsarBin = join(scratch, 'app.asar.unpacked', 'poppler', 'bin');
            await mkdir(fakeBundledBin, {recursive: true});
            await mkdir(fakeMacOsNativeBin, {recursive: true});
            await mkdir(fakeAsarBin, {recursive: true});

            const toolName = process.platform === 'win32' ? 'pdftoppm.exe' : 'pdftoppm';
            const fakeBundledPdftoppm = join(fakeBundledBin, toolName);
            const fakeMacOsPdftoppm = join(fakeMacOsNativeBin, toolName);
            const fakeAsarPdftoppm = join(fakeAsarBin, toolName);
            for (const fakeTool of [fakeBundledPdftoppm, fakeMacOsPdftoppm, fakeAsarPdftoppm]) {
                await writeFile(fakeTool, '#!/bin/sh\nexit 0\n');
                if (process.platform !== 'win32') {
                    await chmod(fakeTool, 0o755);
                }
            }

            expect(() => resolveExternalPdfOracle('pdftoppm', {env: {EVB_PDFTOPPM_PATH: fakeBundledPdftoppm, PATH: ''}})).toThrow(
                /EVB_PDFTOPPM_PATH.*app-bundled resources/u,
            );
            expect(() =>
                resolveExternalPdfOracle('pdftoppm', {env: {EVB_PDFTOPPM_PATH: fakeBundledPdftoppm, PATH: ''}, required: false}),
            ).toThrow(/EVB_PDFTOPPM_PATH.*app-bundled resources/u);
            expect(() => resolveExternalPdfOracle('pdftoppm', {env: {EVB_PDFTOPPM_PATH: fakeMacOsPdftoppm, PATH: ''}})).toThrow(
                /EVB_PDFTOPPM_PATH.*app-bundled resources/u,
            );
            expect(() => resolveExternalPdfOracle('pdftoppm', {env: {EVB_PDFTOPPM_PATH: fakeAsarPdftoppm, PATH: ''}})).toThrow(
                /EVB_PDFTOPPM_PATH.*app-bundled resources/u,
            );
            expect(() => resolveExternalPdfOracle('pdftoppm', {env: {PATH: fakeBundledBin}})).toThrow(/EVB_PDFTOPPM_PATH/u);
            expect(() => resolveCliNativeToolPath('pdftoppm', 'poppler', process.cwd(), fakeBundledPdftoppm)).toThrow(
                /EVB_PDFTOPPM_PATH.*app-bundled resources/u,
            );

            if (process.platform !== 'win32') {
                const symlinkBin = join(scratch, 'external-symlink-bin');
                await mkdir(symlinkBin, {recursive: true});
                const symlinkedTool = join(symlinkBin, 'pdftoppm');
                await symlink(fakeBundledPdftoppm, symlinkedTool);
                expect(() => resolveExternalPdfOracle('pdftoppm', {env: {EVB_PDFTOPPM_PATH: symlinkedTool, PATH: ''}})).toThrow(
                    /EVB_PDFTOPPM_PATH.*app-bundled resources/u,
                );
            }
        } finally {
            await rm(scratch, {recursive: true, force: true});
        }
    });

    it(
        'rejects EVB_PDFTOPPM_PATH pointing into resources/poppler in verify-interop-rendering.mjs and scan-cleanup-corpus-verify.mjs',
        async () => {
            const scratch = await mkdtemp(join(tmpdir(), 'evb-script-reject-bundled-'));
            try {
                const sentinelFile = join(scratch, 'bundled-tool-executed.txt');
                const fakeBundledBin = join(scratch, 'resources', 'poppler', 'darwin-arm64', 'bin');
                await mkdir(fakeBundledBin, {recursive: true});
                const fakeBundledPdftoppm = join(fakeBundledBin, process.platform === 'win32' ? 'pdftoppm.exe' : 'pdftoppm');
                await writeFile(fakeBundledPdftoppm, `#!/bin/sh\necho executed > "${sentinelFile}"\nexit 0\n`);
                if (process.platform !== 'win32') {
                    await chmod(fakeBundledPdftoppm, 0o755);
                }

                const envWithBundledPdftoppm: NodeJS.ProcessEnv = {
                    ...process.env,
                    EVB_PDFTOPPM_PATH: fakeBundledPdftoppm,
                };
                const fixture = resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf');

                const runExpectingRejection = async (scriptPath: string, args: string[]) => {
                    try {
                        await execFileAsync(process.execPath, [scriptPath, ...args], {
                            env: envWithBundledPdftoppm,
                            timeout: nativeToolCommandTimeoutMs,
                        });
                    } catch (error) {
                        return error as Error & {code?: number | string | null; stderr?: string};
                    }
                    throw new Error(`Expected ${scriptPath} to reject bundled EVB_PDFTOPPM_PATH`);
                };

                const interopScript = resolve(process.cwd(), 'scripts/verify-interop-rendering.mjs');
                const interopError = await runExpectingRejection(interopScript, ['--input', fixture]);
                expect(interopError.code).not.toBe(0);
                expect(interopError.stderr ?? '').toMatch(/EVB_PDFTOPPM_PATH.*app-bundled resources/u);

                const corpusScript = resolve(process.cwd(), 'scripts/diagnostics/scan-cleanup-corpus-verify.mjs');
                const corpusError = await runExpectingRejection(corpusScript, []);
                expect(corpusError.code).not.toBe(0);
                expect(corpusError.stderr ?? '').toMatch(/EVB_PDFTOPPM_PATH.*app-bundled resources/u);

                expect(existsSync(sentinelFile)).toBe(false);
            } finally {
                await rm(scratch, {recursive: true, force: true});
            }
        },
        nativeToolContractTestTimeoutMs,
    );

    it('strips Poppler oracle overrides and Poppler PATH directories from launched product environments', async () => {
        const scratch = await mkdtemp(join(tmpdir(), 'evb-oracle-isolate-'));
        try {
            const oracleDir = join(scratch, 'external-poppler-bin');
            const safeDir = join(scratch, 'safe-bin');
            await mkdir(oracleDir, {recursive: true});
            await mkdir(safeDir, {recursive: true});
            const fakePdftotext = join(oracleDir, process.platform === 'win32' ? 'pdftotext.exe' : 'pdftotext');
            await writeFile(fakePdftotext, '#!/bin/sh\nexit 0\n');
            if (process.platform !== 'win32') {
                await chmod(fakePdftotext, 0o755);
            }

            const driverEnv: NodeJS.ProcessEnv = {
                PATH: [oracleDir, safeDir].join(delimiter),
                EVB_PDFTOTEXT_PATH: fakePdftotext,
                EVB_PDFTOPPM_PATH: fakePdftotext,
                EVB_PDFIMAGES_PATH: fakePdftotext,
                EVB_PDFINFO_PATH: fakePdftotext,
                KEEP_ME: '1',
            };
            expect(resolveExternalPdfOracle('pdftotext', {env: driverEnv})).toBe(fakePdftotext);

            const productEnv = createProductEnvWithoutPopplerOracle(driverEnv, {shadowDirRoot: scratch});
            expect(productEnv.KEEP_ME).toBe('1');
            expect(productEnv.EVB_PDFTOTEXT_PATH).toBeUndefined();
            expect(productEnv.EVB_PDFTOPPM_PATH).toBeUndefined();
            expect(productEnv.EVB_PDFIMAGES_PATH).toBeUndefined();
            expect(productEnv.EVB_PDFINFO_PATH).toBeUndefined();
            expect(productEnv.PATH).toBe(safeDir);
            expect(() => resolveExternalPdfOracle('pdftotext', {env: productEnv})).toThrow(/EVB_PDFTOTEXT_PATH/u);
        } finally {
            await rm(scratch, {recursive: true, force: true});
        }
    });
});

describe('shipped native document binary contracts', () => {
    it(
        'keeps qpdf WASM JSON compatible with the JavaScript page contract',
        async () => {
            const fixture = resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf');
            const {stdout} = await runDesktopQpdfWasm(
                {command: 'inspect', inspect: {kind: 'json', inputPath: fixture}},
                {
                    timeoutMs: nativeToolCommandTimeoutMs,
                    commandLabel: 'qpdf(json-contract-test)',
                },
            );
            const result = JSON.parse(stdout) as {
                pages?: unknown[];
                qpdf?: unknown;
                version?: number;
            };

            expect(result.version).toBe(2);
            expect(result.pages).toHaveLength(1);
            expect(result.qpdf).toBeTruthy();
        },
        nativeToolContractTestTimeoutMs,
    );

    it(
        'keeps external pdftotext oracle output compatible with the JavaScript text contract',
        async () => {
            const fixture = resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf');
            const {stdout} = await execFileAsync(resolveExternalPdfOracle('pdftotext'), [fixture, '-'], {
                timeout: nativeToolCommandTimeoutMs,
            });

            expect(stdout).toContain('Hello Arabic world');
            expect(stdout).toContain('First');
            expect(stdout).toContain('Second text box');
        },
        nativeToolContractTestTimeoutMs,
    );

    it(
        'extracts every page across Poppler windows and releases aborted or stale extraction',
        async () => {
            const directory = await mkdtemp(join(tmpdir(), 'evb-search-text-pages-'));
            try {
                const pdfPath = join(directory, 'search-text-pages.pdf');
                const document = await PDFDocument.create();
                const font = await document.embedFont(StandardFonts.Helvetica);
                const expectedPageNumbers = Array.from({length: 260}, (_value, index) => index + 1);
                for (const pageNumber of expectedPageNumbers) {
                    const page = document.addPage([612, 792]);
                    page.drawText(`EVB_SEARCH_WINDOW_PAGE_${pageNumber}`, {
                        font,
                        size: 18,
                        x: 24,
                        y: 720,
                    });
                }
                await writeFile(pdfPath, await document.save());

                const pages = [];
                for await (const page of streamPdfPageTexts(pdfPath)) {
                    pages.push(page);
                }

                expect(pages.map((page) => page.pageNumber)).toEqual(expectedPageNumbers);
                pages.forEach((page, index) => {
                    expect(page.text).toContain(`EVB_SEARCH_WINDOW_PAGE_${expectedPageNumbers[index]}`);
                });

                const selected = await readPdfPageTexts(pdfPath, [1, 259]);
                expect(selected.map((page) => page.text)).toEqual(['EVB_SEARCH_WINDOW_PAGE_1', 'EVB_SEARCH_WINDOW_PAGE_259']);
                expect(await readPdfPageTexts(pdfPath, [])).toEqual([]);

                const controller = new AbortController();
                const aborted = streamPdfPageTexts(pdfPath, {signal: controller.signal});
                expect((await aborted.next()).value?.text).toContain('EVB_SEARCH_WINDOW_PAGE_1');
                controller.abort();
                await expect(aborted.next()).rejects.toThrow(/abort/iu);

                const stale = streamPdfPageTexts(pdfPath);
                for (let index = 0; index < 256; index += 1) {
                    await stale.next();
                }
                document.getPages()[0]?.drawText('New revision', {font});
                await writeFile(pdfPath, await document.save());
                await expect(stale.next()).rejects.toThrow('PDF source changed during text extraction');
            } finally {
                await rm(directory, {
                    recursive: true,
                    force: true,
                });
            }
        },
        nativeToolContractTestTimeoutMs,
    );

    it(
        'leaves text a CropBox hides out of search pages only',
        async () => {
            const directory = await mkdtemp(join(tmpdir(), 'evb-search-text-crop-'));
            try {
                const pdfPath = join(directory, 'search-text-crop.pdf');
                const document = await PDFDocument.create();
                const font = await document.embedFont(StandardFonts.Helvetica);
                const setups = [
                    {rotation: 0},
                    {rotation: 90},
                    {rotation: 180},
                    {rotation: 270},
                    {
                        rotation: 0,
                        invisible: true,
                    },
                    {
                        rotation: 0,
                        uncropped: true,
                    },
                ];
                // The same pages again from page 257 start the next 256-page
                // window, whose page boxes are read together with the first's.
                const secondWindowStart = 256;
                // Each cropped page shows CROP_SHOWN_<n> and hides CROP_HIDDEN_<n> above its CropBox.
                for (const [index, setup] of [
                    ...setups,
                    ...Array.from({length: secondWindowStart - setups.length}, () => ({
                        rotation: 0,
                        blank: true,
                    })),
                    ...setups,
                ].entries()) {
                    const page = document.addPage([600, 800]);
                    if ('blank' in setup) {
                        continue;
                    }
                    if (!setup.uncropped) {
                        page.setCropBox(100, 100, 300, 400);
                    }
                    page.setRotation(degrees(setup.rotation));
                    if (setup.invisible) {
                        page.pushOperators(pushGraphicsState(), setTextRenderingMode(TextRenderingMode.Invisible));
                    }
                    page.drawText(`CROP_SHOWN_${index + 1}`, {
                        font,
                        size: 14,
                        x: 150,
                        y: 300,
                    });
                    page.drawText(`CROP_HIDDEN_${index + 1}`, {
                        font,
                        size: 14,
                        x: 150,
                        y: 650,
                    });
                    if (setup.invisible) {
                        page.pushOperators(popGraphicsState());
                    }
                }
                await writeFile(pdfPath, await document.save());

                const readAll = async (visiblePageOnly: boolean) => {
                    const pages = [];
                    for await (const page of streamPdfPageTexts(pdfPath, {visiblePageOnly})) {
                        pages.push(page.text);
                    }
                    return pages;
                };
                const visible = await readAll(true);
                expect(visible).toHaveLength(secondWindowStart + setups.length);
                for (const first of [0, secondWindowStart]) {
                    const pages = visible.slice(first, first + setups.length);
                    pages.forEach((text, index) => expect(text).toContain(`CROP_SHOWN_${first + index + 1}`));
                    expect(pages.slice(0, 5).join('\n')).not.toContain('CROP_HIDDEN');
                    expect(pages[5]).toContain(`CROP_HIDDEN_${first + 6}`);
                }
                // Export and assistant reads keep reading the whole page.
                expect((await readAll(false)).join('\n')).toContain('CROP_HIDDEN_1');
            } finally {
                await rm(directory, {
                    recursive: true,
                    force: true,
                });
            }
        },
        nativeToolContractTestTimeoutMs,
    );
});
