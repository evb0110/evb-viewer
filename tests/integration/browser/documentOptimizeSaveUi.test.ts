import {execFile} from 'node:child_process';
import {createHash} from 'node:crypto';
import {readFileSync, writeFileSync, rmSync, mkdirSync, mkdtempSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {resolve} from 'node:path';
import {promisify} from 'node:util';
import {
    PDFDocument,
    PDFName,
    pushGraphicsState,
    popGraphicsState,
    concatTransformationMatrix,
    drawObject,
    setTextRenderingMode,
    TextRenderingMode,
} from 'pdf-lib';
import type {IPdfOptimizeCandidateResult, IPdfOptimizeOptions, IPdfOptimizeResult} from '@contracts/electronApiDocuments';
import {runDesktopQpdfWasm} from '@electron/native-tools/qpdfWasmWorkerClient';
import {PDF_OPTIMIZE_PRESET_SETTINGS, resolvePdfOptimizeSettings} from '@pdf-core/pdfOptimization';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
import {
    observeOptimizeDraft,
    readOptimizeDraftPixels,
    readOptimizeDraftProbe,
    releaseFirstOptimizeDraftEncode,
} from '@tests/helpers/observeOptimizeDraft';
import {chromium, type BrowserContext, type Page} from 'playwright';
import {afterEach, beforeEach, describe, expect, it} from 'vitest';
import type {IBrowserLifecycleTestApi} from './documentLifecycleTestHelpers';
import {
    openPdfFromChooser,
    lifecycle,
    waitForOpenFileReady,
    keepFileChooserInterceptionEnabled,
    addNote,
    noteTexts,
    settleActiveOpen,
} from './documentLifecycleTestHelpers';

const execFileAsync = promisify(execFile);

/** The fixture scan: 800 × 1200 pixels on a 400 × 600 pt page, so 144 DPI. */
const SCAN_PIXELS = {
    width: 800,
    height: 1200,
} as const;
const SCAN_PAGE_SIZE = {
    width: 400,
    height: 600,
} as const;
const SCAN_DPI = 144;

/** What the instrumented capability saw, read back from the page. */
interface IOptimizeUiLog {
    pickerCalls: Array<{activation: boolean; inClickTask?: boolean; mode?: string}>;
    inspections: Array<{pickerCallsBefore: number; pageCount: number}>;
    prepares: Array<{
        options: IPdfOptimizeOptions;
        pickerCallsAtStart: number;
        result?: Pick<IPdfOptimizeCandidateResult, 'outcome' | 'originalBytes' | 'optimizedBytes' | 'validation'> & {candidateId?: string};
    }>;
    /** How each Save Copy picker ended: a target, or cancelled. */
    selections: Array<'picked' | 'cancelled'>;
    saves: Array<{candidateId: string; result: IPdfOptimizeResult; bytes: number[] | null}>;
    cancels: Array<{canceled: boolean}>;
}

/**
 * An uncompressed RGB scan with paper texture and dark text-like bars under
 * hidden OCR text. The deterministic texture keeps it a useful compression
 * fixture.
 */
async function createUncompressedScanFixture(width: number, height: number) {
    const pdf = await PDFDocument.create();
    pdf.setCreationDate(new Date(0));
    pdf.setModificationDate(new Date(0));
    const scanPage = pdf.addPage([SCAN_PAGE_SIZE.width, SCAN_PAGE_SIZE.height]);
    const pixels = new Uint8Array(width * height * 3);
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            const value = y % 65 < 9 && x > 90 && x < 1080 ? 35 : 230 + ((x * 17 + y * 29) % 25);
            pixels.fill(value, (y * width + x) * 3, (y * width + x) * 3 + 3);
        }
    }
    const scan = pdf.context.register(
        pdf.context.stream(pixels, {
            Type: 'XObject',
            Subtype: 'Image',
            Width: width,
            Height: height,
            BitsPerComponent: 8,
            ColorSpace: 'DeviceRGB',
        }),
    );
    const scanName = scanPage.node.newXObject('Scan', scan);
    scanPage.pushOperators(
        pushGraphicsState(),
        concatTransformationMatrix(SCAN_PAGE_SIZE.width, 0, 0, SCAN_PAGE_SIZE.height, 0, 0),
        drawObject(scanName),
        popGraphicsState(),
    );
    scanPage.pushOperators(setTextRenderingMode(TextRenderingMode.Invisible));
    scanPage.drawText('Hidden OCR survives Optimize', {
        x: 40,
        y: 550,
        size: 14,
    });
    scanPage.pushOperators(setTextRenderingMode(TextRenderingMode.Fill));
    return Buffer.from(await pdf.save({useObjectStreams: false}));
}

/**
 * Records what the dialog asks of the documents capability: inspections,
 * candidate runs with the options they were given, cancels, and saves with the
 * bytes each wrote. The Save Copy wrapper calls through synchronously, so the
 * picker still opens inside the click.
 */
async function installOptimizeUiLog(page: Page) {
    await page.evaluate(`(async () => {
        const {getDocumentFilesCapability} = await import('/_nuxt/utils/platformDocuments.ts');
        const {browserDocumentStore: store} = await import('/_nuxt/platform/browserDocumentStore.ts');
        const files = getDocumentFilesCapability();
        const pickerCalls = Reflect.get(window, '__optimizePickerCalls') ?? [];
        const log = {pickerCalls, inspections: [], prepares: [], selections: [], saves: [], cancels: []};
        Reflect.set(window, '__optimizeLog', log);
        const inspect = files.inspectPdfForOptimization.bind(files);
        files.inspectPdfForOptimization = async (...args) => {
            const pickerCallsBefore = pickerCalls.length;
            const report = await inspect(...args);
            log.inspections.push({pickerCallsBefore, pageCount: report.pageCount});
            return report;
        };
        const prepare = files.prepareOptimizedPdfCandidate.bind(files);
        files.prepareOptimizedPdfCandidate = async (...args) => {
            const entry = {options: JSON.parse(JSON.stringify(args[1])), pickerCallsAtStart: pickerCalls.length};
            log.prepares.push(entry);
            const result = await prepare(...args);
            entry.result = {
                outcome: result.outcome,
                candidateId: result.candidateId,
                originalBytes: result.originalBytes,
                optimizedBytes: result.optimizedBytes,
                validation: result.validation,
            };
            return result;
        };
        const cancel = files.cancelPdfOptimize.bind(files);
        files.cancelPdfOptimize = async (...args) => {
            const result = await cancel(...args);
            log.cancels.push(result);
            return result;
        };
        const prepareSave = files.prepareSaveOptimizedPdfCandidate.bind(files);
        files.prepareSaveOptimizedPdfCandidate = (...args) =>
            prepareSave(...args).then((write) => {
                log.selections.push(write ? 'picked' : 'cancelled');
                return write && (async (path, candidateId, revision) => {
                const result = await write(path, candidateId, revision);
                log.saves.push({
                    candidateId,
                    result,
                    bytes: result.path ? Array.from(await store.read(result.path)) : null,
                });
                return result;
            });
            });
    })()`);
}

async function openOptimizeDialog(page: Page) {
    await page
        .getByRole('button', {
            name: 'Menu',
            exact: true,
        })
        .click();
    const optimize = page.getByRole('menuitem', {name: /^Optimize PDF/u});
    await expect.poll(() => optimize.count(), {timeout: 5000}).toBe(1);
    await optimize.click();
    await page
        .getByRole('dialog', {
            name: 'Optimize PDF',
            exact: true,
        })
        .waitFor();
}

/** Asserts a formatted size such as `1.25 MB` describes `bytes`. */
function expectDisplayedBytes(label: string, bytes: number) {
    const match = label.match(/([\d.]+)\s*(B|KB|MB|GB|TB)\b/u);
    expect(match, `a readable byte size in ${JSON.stringify(label)}`).not.toBeNull();
    const [, value = '', unit = ''] = match!;
    const divisor = 1024 ** ['B', 'KB', 'MB', 'GB', 'TB'].indexOf(unit);
    const precision = value.split('.')[1]?.length ?? 0;
    expect(Number(value), `displayed size ${label} must describe ${bytes} bytes`).toBeCloseTo(bytes / divisor, precision);
}

/** Every image `pdfimages -list` reports, with its pixel size and encoding. */
async function listPdfImages(pdfPath: string) {
    const {stdout} = await execFileAsync(resolveExternalPdfOracle('pdfimages'), ['-list', pdfPath]);
    return stdout
        .split('\n')
        .filter((line) => /^\s*\d+\s+\d+\s+image\s/u.test(line))
        .map((line) => {
            const fields = line.trim().split(/\s+/u);
            return {
                page: Number(fields[0]),
                width: Number(fields[3]),
                height: Number(fields[4]),
                encoding: fields[8] ?? '',
            };
        });
}

describe('browser document lifecycle UI', () => {
    let temporaryDirectory: string;
    let persistentContext: BrowserContext | undefined;

    beforeEach(() => {
        temporaryDirectory = mkdtempSync(resolve(tmpdir(), 'evb-optimize-'));
    });

    afterEach(async () => {
        try {
            await persistentContext?.close();
        } finally {
            persistentContext = undefined;
            if (temporaryDirectory) {
                rmSync(temporaryDirectory, {recursive: true, force: true});
            }
        }
    });

    // Behavior contract: Optimize first builds a staged candidate with no
    // picker, shows its exact sizes, and only Save Copy picks a target, inside
    // its own click. The saved copy keeps live text and editable annotations,
    // and the bytes it published become the next Save base.
    it('optimizes a dirty PDF into a Ready candidate, then saves exactly that copy from Save Copy', async () => {
        const context = await chromium.launchPersistentContext(resolve(temporaryDirectory, 'profile'), {
            headless: true,
            channel: 'chromium',
            viewport: {
                width: 1600,
                height: 1000,
            },
        });
        persistentContext = context;
        const page = await context.newPage();
        let stage = 'fixture';
        const diagnostics: string[] = [];
        page.on('crash', () => diagnostics.push('PAGE CRASH'));
        page.on('close', () => diagnostics.push('PAGE CLOSE'));
        page.on('console', (message) => {
            diagnostics.push(`${message.type()}: ${message.text()}`);
            if (message.type() === 'error' || message.type() === 'warning') {
                void Promise.all(message.args().map((argument) => argument.jsonValue().catch(() => null))).then((arguments_) =>
                    diagnostics.push(JSON.stringify(arguments_)),
                );
            }
        });
        page.on('pageerror', (error) => diagnostics.push(`pageerror: ${String(error)}`));
        const outputDirectory = resolve(process.cwd(), '.devkit/optimize-ui-evidence');
        mkdirSync(outputDirectory, {recursive: true});
        const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');
        const readLog = () => page.evaluate(() => Reflect.get(window, '__optimizeLog') as IOptimizeUiLog);
        const dialog = page.getByRole('dialog', {
            name: 'Optimize PDF',
            exact: true,
        });
        try {
            const original = await createUncompressedScanFixture(SCAN_PIXELS.width, SCAN_PIXELS.height);
            writeFileSync(resolve(outputDirectory, 'fixture.pdf'), original);
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);
            await page.evaluate(async (bytes) => {
                const directory = await navigator.storage.getDirectory();
                const source = await directory.getFileHandle('original-scan.pdf', {create: true});
                const writer = await source.createWritable();
                await writer.write(Uint8Array.from(bytes));
                await writer.close();
                Reflect.set(window, '__optimizeOriginalHandle', source);
                // A picker call made in the click's own task, before any timer of it ran.
                window.addEventListener(
                    'click',
                    () => {
                        Reflect.set(window, '__inClickTask', true);
                        setTimeout(() => Reflect.set(window, '__inClickTask', false), 0);
                    },
                    {capture: true},
                );
                const pickerCalls: Array<{activation: boolean; inClickTask: boolean; mode: string}> = [];
                Reflect.set(window, '__optimizePickerCalls', pickerCalls);
                Reflect.set(window, '__optimizePickerMode', 'save');
                // This activation-sensitive OPFS fixture is not a native picker.
                Reflect.set(window, 'showSaveFilePicker', async () => {
                    const mode = String(Reflect.get(window, '__optimizePickerMode'));
                    pickerCalls.push({
                        activation: navigator.userActivation.isActive,
                        inClickTask: Reflect.get(window, '__inClickTask') === true,
                        mode,
                    });
                    if (!navigator.userActivation.isActive) {
                        throw new DOMException('No user activation', 'SecurityError');
                    }
                    if (mode === 'cancel') {
                        Reflect.set(window, '__optimizePickerMode', 'save');
                        throw new DOMException('The user aborted a request.', 'AbortError');
                    }
                    return directory.getFileHandle('optimized-scan.pdf', {create: true});
                });
            }, Array.from(original));
            // Bind the byte-identical native target before the open takes its
            // revision. This setup must not invalidate a document already open.
            await page.evaluate(`(async () => {
                const {browserDocumentStore: store} = await import('/_nuxt/platform/browserDocumentStore.ts');
                const register = store.registerFileWithOwnership.bind(store);
                store.registerFileWithOwnership = async (file, options = {}) => {
                    store.registerFileWithOwnership = register;
                    return register(file, {...options, saveHandle: Reflect.get(window, '__optimizeOriginalHandle')});
                };
            })()`);
            keepFileChooserInterceptionEnabled(page);
            const chooser = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            await (
                await chooser
            ).setFiles({
                name: 'original-scan.pdf',
                mimeType: 'application/pdf',
                buffer: original,
            });
            await page.locator('.page_container--rendered canvas').first().waitFor();
            await settleActiveOpen(page);
            const originalRef = await page.evaluate(() => {
                const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                return api.readActiveWorkspaceStateValues?.<{originalPath: string}>(['originalPath']).originalPath;
            });
            expect(originalRef).toBeDefined();
            const readOriginal = () =>
                page.evaluate(async () => {
                    const source = await (await navigator.storage.getDirectory()).getFileHandle('original-scan.pdf');
                    return Array.from(new Uint8Array(await (await source.getFile()).arrayBuffer()));
                });
            await addNote(page, 'Dirty note survives Optimize', {
                x: 170,
                y: 220,
            });
            await installOptimizeUiLog(page);

            stage = 'inspecting';
            await openOptimizeDialog(page);
            await expect.poll(async () => (await readLog()).inspections.length, {timeout: 30_000}).toBe(1);
            await expect.poll(() => dialog.getByTestId('optimize-pdf-composition').innerText(), {timeout: 30_000}).toContain('1 Flate/raw');
            expect(await dialog.getByTestId('optimize-pdf-composition').innerText()).toContain(`~${SCAN_DPI} DPI`);
            expect((await readLog()).pickerCalls, 'opening Optimize inspects without a picker').toEqual([]);
            expect(await dialog.getByTestId('optimize-pdf-dirty-note').isVisible()).toBe(true);

            stage = 'optimizing (Keep original)';
            await dialog.getByRole('radio', {name: /^High quality/u}).click();
            await dialog.getByTestId('optimize-pdf-custom-toggle').click();
            await dialog.getByTestId('optimize-pdf-dpi-original').click();
            await expect.poll(() => dialog.getByTestId('optimize-pdf-custom-badge').isVisible()).toBe(true);
            stage = 'previewing JPEG quality on the last saved revision';
            await page.evaluate(observeOptimizeDraft);
            const slider = dialog.getByTestId('optimize-pdf-quality');
            const thumb = slider.getByRole('slider');
            const track = slider.locator('[data-slot="track"]');
            await thumb.scrollIntoViewIfNeeded();
            const start = (await thumb.boundingBox())!;
            const bounds = (await track.boundingBox())!;
            const y = start.y + start.height / 2;
            await page.mouse.move(start.x + start.width / 2, y);
            await page.mouse.down();
            await page.mouse.move(bounds.x + bounds.width * 0.3, y, {steps: 5});
            await page.mouse.up();
            await expect.poll(async () => (await page.evaluate(readOptimizeDraftProbe)).qualities.length).toBe(1);
            await thumb.press('ArrowRight');
            const finalQuality = Number(await thumb.getAttribute('aria-valuenow'));
            const draft = dialog.getByTestId('optimize-pdf-draft');
            const after = draft.getByTestId('optimize-pdf-preview-after');
            expect(await draft.innerText()).toContain('Draft preview · page 1');
            expect(await draft.innerText()).toContain('JPEG quality sample');
            expect(await draft.innerText()).toContain('Last saved revision');
            expect(await draft.getByTestId('optimize-pdf-preview-page').count()).toBe(0);
            expect(await after.count()).toBe(0);
            expect(await dialog.getByTestId('optimize-pdf-save-copy').count()).toBe(0);
            await page.evaluate(releaseFirstOptimizeDraftEncode);
            await after.waitFor();
            const firstPixels = await page.evaluate(readOptimizeDraftPixels);
            const firstDraft = await page.evaluate(readOptimizeDraftProbe);
            expect(firstDraft.qualities).toHaveLength(2);
            expect(firstDraft.qualities[0]).not.toBe(finalQuality);
            expect(firstDraft.qualities[1]).toBe(finalQuality);
            expect(firstDraft.afterUrls).toHaveLength(1);
            expect(firstDraft.samples).toBe(1);

            // Return to the preset quality so the existing full-Optimize proof uses its original settings.
            const defaultQuality = PDF_OPTIMIZE_PRESET_SETTINGS.highQuality.jpegQuality;
            for (let quality = finalQuality; quality < defaultQuality; quality += 1) {
                await thumb.press('ArrowRight');
            }
            await expect.poll(() => thumb.getAttribute('aria-valuenow')).toBe(String(defaultQuality));
            await after.waitFor();
            expect(await page.evaluate(readOptimizeDraftPixels)).not.toEqual(firstPixels);
            expect((await page.evaluate(readOptimizeDraftProbe)).samples).toBe(1);
            expect(Buffer.from(await readOriginal())).toEqual(original);
            expect(await dialog.getByTestId('optimize-pdf-dirty-note').isVisible()).toBe(true);
            expect((await readLog()).pickerCalls).toEqual([]);
            expect((await readLog()).prepares).toEqual([]);

            stage = 'optimizing (Keep original)';
            await dialog.getByTestId('optimize-pdf-submit').click();
            await dialog.getByTestId('optimize-pdf-ready').waitFor({timeout: 120_000});
            let log = await readLog();
            expect(log.pickerCalls, 'Optimize builds the candidate without any picker').toEqual([]);
            expect(log.prepares).toHaveLength(1);
            const keepOriginal = log.prepares[0]!;
            expect(keepOriginal.options).toEqual({
                preset: 'custom',
                settings: {
                    ...PDF_OPTIMIZE_PRESET_SETTINGS.highQuality,
                    maxDpi: null,
                },
            });
            expect(resolvePdfOptimizeSettings(keepOriginal.options).pageRaster?.maxDpi).toBeNull();
            expect(keepOriginal.result).toMatchObject({
                outcome: 'ready',
                validation: {isValid: true},
            });
            expect(keepOriginal.result!.optimizedBytes).toBeLessThan(keepOriginal.result!.originalBytes!);
            // Unsaved notes were saved into the original before the candidate was made from it.
            const originalAfterDirtySave = Buffer.from(await readOriginal());
            expect(originalAfterDirtySave.subarray(0, original.length)).toEqual(original);
            expect(noteTexts(await PDFDocument.load(originalAfterDirtySave), '/Text')).toContain('Dirty note survives Optimize');
            expect(keepOriginal.result!.originalBytes).toBe(originalAfterDirtySave.length);
            expect(await dialog.getByTestId('optimize-pdf-dirty-note').count()).toBe(0);

            stage = 'adjusting to 300 DPI';
            await dialog.getByTestId('optimize-pdf-adjust').click();
            await dialog.getByTestId('optimize-pdf-ready').waitFor({state: 'detached'});
            await dialog.getByTestId('optimize-pdf-dpi-300').click();
            await dialog.getByTestId('optimize-pdf-submit').click();
            await dialog.getByTestId('optimize-pdf-ready').waitFor({timeout: 120_000});
            log = await readLog();
            expect(log.pickerCalls).toEqual([]);
            expect(log.prepares).toHaveLength(2);
            const at300 = log.prepares[1]!;
            expect(at300.options).toEqual({
                preset: 'custom',
                settings: {
                    ...PDF_OPTIMIZE_PRESET_SETTINGS.highQuality,
                    maxDpi: 300,
                },
            });
            expect(resolvePdfOptimizeSettings(at300.options).pageRaster?.maxDpi).toBe(300);
            expect(at300.result).toMatchObject({
                outcome: 'ready',
                validation: {isValid: true},
                originalBytes: originalAfterDirtySave.length,
            });
            const candidate = at300.result!;
            expect(candidate.optimizedBytes).toBeLessThan(candidate.originalBytes!);
            const readySizes = await dialog.getByTestId('optimize-pdf-ready-sizes').innerText();
            const [displayedOriginal = '', displayedOptimized = ''] = readySizes.split('→');
            expectDisplayedBytes(displayedOriginal, candidate.originalBytes!);
            expectDisplayedBytes(displayedOptimized, candidate.optimizedBytes!);
            expect(readySizes).toMatch(/\d+% smaller/u);
            await page.screenshot({path: resolve(outputDirectory, 'ready.png')});

            stage = 'comparing the sample page before and after';
            const inspectToggle = dialog.getByTestId('optimize-pdf-inspect-toggle');
            if ((await inspectToggle.getAttribute('aria-expanded')) !== 'true') {
                await inspectToggle.click();
            }
            const previewImages = [dialog.getByTestId('optimize-pdf-preview-before'), dialog.getByTestId('optimize-pdf-preview-after')];
            const previewSizes = await Promise.all(
                previewImages.map(async (image) => {
                    await image.waitFor({timeout: 60_000});
                    return image.evaluate(async (element: HTMLImageElement) => {
                        await element.decode();
                        return [
                            element.naturalWidth,
                            element.naturalHeight,
                            Number(element.getAttribute('width')),
                            Number(element.getAttribute('height')),
                        ];
                    });
                }),
            );
            // Both PNGs decode at the one size the pair was rendered at.
            expect(previewSizes[0]![0]).toBeGreaterThan(0);
            expect(previewSizes[1]).toEqual(previewSizes[0]);
            expect(previewSizes[0]!.slice(0, 2)).toEqual(previewSizes[0]!.slice(2));
            await page.screenshot({path: resolve(outputDirectory, 'preview.png')});

            stage = 'cancelling the Save Copy picker';
            await page.evaluate(() => Reflect.set(window, '__optimizePickerMode', 'cancel'));
            await dialog.getByTestId('optimize-pdf-save-copy').click();
            await expect.poll(async () => (await readLog()).selections).toEqual(['cancelled']);
            await expect.poll(() => dialog.getByTestId('optimize-pdf-save-copy').isEnabled()).toBe(true);
            expect(await dialog.getByTestId('optimize-pdf-ready').isVisible(), 'a cancelled picker keeps the Ready card').toBe(true);
            expect(await dialog.getByTestId('optimize-pdf-ready-sizes').innerText()).toBe(readySizes);
            log = await readLog();
            expect(log.saves).toEqual([]);
            expect(log.prepares, 'the candidate is kept, not rebuilt').toHaveLength(2);
            const outputExists = await page.evaluate(async () => {
                const directory = await navigator.storage.getDirectory();
                return directory.getFileHandle('optimized-scan.pdf').then(
                    () => true,
                    () => false,
                );
            });
            expect(outputExists, 'a cancelled picker writes nothing').toBe(false);

            stage = 'saving the copy';
            await dialog.getByTestId('optimize-pdf-save-copy').click();
            await expect.poll(async () => (await readLog()).saves.length, {timeout: 120_000}).toBe(1);
            await dialog.waitFor({state: 'hidden'});
            log = await readLog();
            expect(log.pickerCalls).toEqual([
                {activation: true, inClickTask: true, mode: 'cancel'},
                {activation: true, inClickTask: true, mode: 'save'},
            ]);
            expect(log.selections).toEqual(['cancelled', 'picked']);
            expect(log.prepares, 'Save Copy saves the staged candidate without optimizing again').toHaveLength(2);
            const saved = log.saves[0]!;
            expect(saved.candidateId).toBe(candidate.candidateId);
            expect(saved.result.outcome).toBe('saved');
            await settleActiveOpen(page);
            stage = 'reading published bytes';
            const state = await page.evaluate(() => {
                const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                return api.readActiveWorkspaceStateValues?.<{
                    originalPath: string;
                    workingCopyPath: string;
                }>(['originalPath', 'workingCopyPath']);
            });
            expect(state).toBeDefined();
            const returnedBytes = Buffer.from(saved.bytes ?? []);
            // Handle-backed and source-proxy records own a file reference, not
            // an inline payload. Read each through the real repository resolver.
            const readStored = (ref: string) =>
                page.evaluate<number[]>(`(async () => {
                const {browserDocumentStore: store} = await import('/_nuxt/platform/browserDocumentStore.ts');
                return Array.from(await store.read(${JSON.stringify(ref)}));
            })()`);
            const storedBytes = Buffer.from(await readStored(saved.result.path!));
            const adoptedBytes = Buffer.from(await readStored(state!.workingCopyPath));
            const readOutput = () =>
                page.evaluate(async () => {
                    const directory = await navigator.storage.getDirectory();
                    return Array.from(
                        new Uint8Array(await (await (await directory.getFileHandle('optimized-scan.pdf')).getFile()).arrayBuffer()),
                    );
                });
            const savedBytes = Buffer.from(await readOutput());
            expect(saved.result.path).not.toBe(originalRef);
            // The saved copy is the staged candidate, byte for byte in size.
            expect(savedBytes.length).toBe(candidate.optimizedBytes);
            expect(saved.result.optimizedBytes).toBe(savedBytes.length);
            expect(savedBytes.length).toBeLessThan(saved.result.originalBytes!);
            expect(
                [returnedBytes, storedBytes, adoptedBytes].map((bytes) => ({
                    size: bytes.length,
                    hash: sha256(bytes),
                })),
            ).toEqual(
                Array.from({length: 3}, () => ({
                    size: savedBytes.length,
                    hash: sha256(savedBytes),
                })),
            );
            expect(state!.originalPath).toBe(saved.result.path);
            expect(Buffer.from(await readOriginal())).toEqual(originalAfterDirtySave);
            const savedPath = resolve(outputDirectory, 'optimized.pdf');
            writeFileSync(savedPath, savedBytes);
            const check = await runDesktopQpdfWasm(
                {command: 'check', inputPath: savedPath},
                {
                    allowedExitCodes: [0, 3],
                    commandLabel: 'qpdf(browser-optimize-check)',
                },
            );
            expect([0, 3], check.stderr).toContain(check.exitCode);
            const savedPdf = await PDFDocument.load(savedBytes);
            expect(savedPdf.getPage(0).getSize()).toEqual({
                width: SCAN_PAGE_SIZE.width,
                height: SCAN_PAGE_SIZE.height,
            });
            expect(noteTexts(savedPdf, '/Text')).toContain('Dirty note survives Optimize');
            // A 300 DPI cap never upscales this 144 DPI scan: it keeps its pixels.
            const images = await listPdfImages(savedPath);
            expect(images).toEqual([
                expect.objectContaining({
                    width: SCAN_PIXELS.width,
                    height: SCAN_PIXELS.height,
                    encoding: 'jpeg',
                }),
            ]);
            stage = 'reopening';
            const reopened = await context.newPage();
            await openPdfFromChooser(reopened, savedPath);
            await expect.poll(() => reopened.locator('.textLayer').first().innerText()).toContain('Hidden OCR survives Optimize');
            await settleActiveOpen(reopened);
            const pageBounds = await reopened.locator('.page_container--rendered[data-page="1"]').first().boundingBox();
            expect(pageBounds).not.toBeNull();
            expect(pageBounds!.width / pageBounds!.height).toBeCloseTo(2 / 3, 2);
            stage = 'editing reopened note';
            await reopened.locator('.pdf-annotation-editor-note').first().click();
            const noteEditor = reopened.getByRole('textbox', {
                name: 'Write annotation note',
                exact: true,
            });
            await expect.poll(() => noteEditor.inputValue()).toBe('Dirty note survives Optimize');
            await noteEditor.fill('Reopened note remains editable');
            await reopened.screenshot({path: resolve(outputDirectory, 'reopened-editable.png')});
            await reopened
                .getByRole('button', {
                    name: 'Minimize note',
                    exact: true,
                })
                .click();
            const reopenedDownload = reopened.waitForEvent('download');
            await reopened
                .getByRole('button', {
                    name: 'Save',
                    exact: true,
                })
                .click();
            const editedPath = await (await reopenedDownload).path();
            writeFileSync(resolve(outputDirectory, 'reopened-edited.pdf'), readFileSync(editedPath!));
            expect(noteTexts(await PDFDocument.load(readFileSync(editedPath!)), '/Text')).toContain('Reopened note remains editable');
            await reopened.screenshot({path: resolve(outputDirectory, 'reopened.png')});
            await reopened.close();
            await addNote(page, 'Later ordinary Save uses adopted copy', {
                x: 270,
                y: 320,
            });
            await page
                .getByRole('button', {
                    name: 'Save',
                    exact: true,
                })
                .click();
            await expect
                .poll(async () => Array.from(noteTexts(await PDFDocument.load(Buffer.from(await readOutput())), '/Text')), {
                    timeout: 30_000,
                })
                .toEqual(expect.arrayContaining(['Dirty note survives Optimize', 'Later ordinary Save uses adopted copy']));
            expect(Buffer.from(await readOriginal())).toEqual(originalAfterDirtySave);
            writeFileSync(resolve(outputDirectory, 'dirty-original.pdf'), originalAfterDirtySave);
            const laterSave = Buffer.from(await readOutput());
            writeFileSync(resolve(outputDirectory, 'later-save.pdf'), laterSave);
            writeFileSync(
                resolve(outputDirectory, 'evidence.json'),
                JSON.stringify(
                    {
                        picker: 'activation-sensitive OPFS fixture, not native',
                        pickerCalls: log.pickerCalls,
                        prepares: log.prepares,
                        readySizes,
                        images,
                        geometry: {
                            width: SCAN_PAGE_SIZE.width,
                            height: SCAN_PAGE_SIZE.height,
                            renderedAspect: pageBounds!.width / pageBounds!.height,
                        },
                        reopenedHiddenText: 'Hidden OCR survives Optimize',
                        reopenedEditedNote: 'Reopened note remains editable',
                        laterSave: {
                            size: laterSave.length,
                            sha256: sha256(laterSave),
                        },
                        originalRef,
                        adoptedOriginalRef: state!.originalPath,
                        adoptedWorkingRef: state!.workingCopyPath,
                        fixture: {
                            size: original.length,
                            sha256: sha256(original),
                        },
                        dirtySavedOriginal: {
                            size: originalAfterDirtySave.length,
                            sha256: sha256(originalAfterDirtySave),
                        },
                        published: {
                            size: savedBytes.length,
                            sha256: sha256(savedBytes),
                        },
                        qpdf: {
                            status: check.exitCode,
                            stdout: check.stdout,
                            stderr: check.stderr,
                        },
                    },
                    null,
                    2,
                ),
            );
        } catch (error) {
            writeFileSync(
                resolve(outputDirectory, 'failure.json'),
                JSON.stringify(
                    {
                        error: String(error),
                        stage,
                        diagnostics,
                        browser: await page
                            .evaluate(() => ({
                                text: document.body.innerText,
                                log: Reflect.get(window, '__optimizeLog'),
                            }))
                            .catch((readError) => ({readError: String(readError)})),
                    },
                    null,
                    2,
                ),
            );
            await page.screenshot({path: resolve(outputDirectory, 'failure.png')}).catch(() => undefined);
            throw error;
        }
    }, 180_000);

    // Cancel ends a run that is under way: no candidate, no notice, no picker,
    // and the dialog can optimize again at once.
    it('cancels an in-flight optimization cleanly without opening a picker', async () => {
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1600,
                height: 900,
            },
        });
        const downloads: string[] = [];
        page.on('download', (download) => downloads.push(download.suggestedFilename()));
        const readLog = () => page.evaluate(() => Reflect.get(window, '__optimizeLog') as IOptimizeUiLog);
        const dialog = page.getByRole('dialog', {
            name: 'Optimize PDF',
            exact: true,
        });
        try {
            await openPdfFromChooser(page, {
                name: 'cancel-scan.pdf',
                mimeType: 'application/pdf',
                buffer: await createUncompressedScanFixture(400, 600),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor();
            await settleActiveOpen(page);
            await page.evaluate(() => {
                const pickerCalls: unknown[] = [];
                Reflect.set(window, '__optimizePickerCalls', pickerCalls);
                Reflect.set(window, 'showSaveFilePicker', async () => {
                    pickerCalls.push({activation: navigator.userActivation.isActive});
                    throw new DOMException('The user aborted a request.', 'AbortError');
                });
            });
            await installOptimizeUiLog(page);
            // Hold the next optimize run where it reads the document, so Cancel
            // lands while the run is registered and under way.
            await page.evaluate(`(async () => {
                const {browserDocumentStore: store} = await import('/_nuxt/platform/browserDocumentStore.ts');
                const readableRevision = store.readableRevision.bind(store);
                const gate = new Promise((release) => Reflect.set(window, '__releaseOptimizeRead', release));
                store.readableRevision = async (...args) => {
                    if (Reflect.get(window, '__gateNextOptimizeRead') === true) {
                        Reflect.set(window, '__gateNextOptimizeRead', false);
                        Reflect.set(window, '__optimizeReadWaiting', true);
                        await gate;
                    }
                    return readableRevision(...args);
                };
            })()`);
            await openOptimizeDialog(page);
            await expect.poll(async () => (await readLog()).inspections.length, {timeout: 30_000}).toBe(1);
            await expect
                .poll(() => dialog.getByTestId('optimize-pdf-composition').innerText(), {timeout: 30_000})
                .not.toContain('Analyzing');

            await page.evaluate(() => Reflect.set(window, '__gateNextOptimizeRead', true));
            await dialog.getByTestId('optimize-pdf-submit').click();
            await dialog.getByTestId('optimize-pdf-progress').waitFor();
            await page.waitForFunction(() => Reflect.get(window, '__optimizeReadWaiting') === true);
            expect(await dialog.getByTestId('optimize-pdf-submit').isDisabled()).toBe(true);
            await dialog.getByTestId('optimize-pdf-cancel').click();
            await expect.poll(async () => (await readLog()).cancels).toContainEqual({canceled: true});
            await page.evaluate(() => (Reflect.get(window, '__releaseOptimizeRead') as () => void)());
            await expect.poll(async () => (await readLog()).prepares[0]?.result?.outcome, {timeout: 60_000}).toBe('cancelled');
            await dialog.getByTestId('optimize-pdf-progress').waitFor({state: 'detached'});
            expect(await dialog.getByTestId('optimize-pdf-ready').count()).toBe(0);
            expect(await dialog.getByTestId('optimize-pdf-notice').count()).toBe(0);
            expect(await dialog.getByTestId('optimize-pdf-cancel').count()).toBe(0);
            expect(await dialog.getByTestId('optimize-pdf-submit').isEnabled()).toBe(true);
            expect((await readLog()).pickerCalls).toEqual([]);
            expect(downloads).toEqual([]);

            // The cancelled run left nothing behind that blocks the next one.
            await dialog.getByTestId('optimize-pdf-submit').click();
            await dialog.getByTestId('optimize-pdf-ready').waitFor({timeout: 120_000});
            const log = await readLog();
            expect(log.prepares).toHaveLength(2);
            expect(log.prepares[1]!.options).toEqual({preset: 'balancedScanned'});
            expect(log.prepares[1]!.result).toMatchObject({
                outcome: 'ready',
                validation: {isValid: true},
            });
            expect(log.pickerCalls).toEqual([]);
            expect(downloads).toEqual([]);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    });

    // T3/T4: lossless Save As publishes the accepted staged note and adopts the exact saved bytes.
    // Existing browser-integration lane budget: 120_000 ms, including reopen and the next ordinary Save.
    it('losslessly optimizes the staged Save As frontier and adopts it for the next save', async () => {
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1600,
                height: 900,
            },
        });
        const savedPath = resolve(temporaryDirectory, 'optimized.pdf');
        try {
            const pdf = await PDFDocument.create();
            pdf.addPage([612, 792]).drawText('Lossless frontier fixture', {
                x: 40,
                y: 720,
            });
            pdf.catalog.set(
                PDFName.of('Fixture'),
                pdf.context.obj(
                    Array.from({length: 2000}, (_, index) =>
                        pdf.context.register(
                            pdf.context.obj({
                                Index: index,
                                Value: `Reachable fixture dictionary ${index}`,
                            }),
                        ),
                    ),
                ),
            );
            const original = Buffer.from(await pdf.save({useObjectStreams: false}));
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
            });
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);
            await page.locator('.rail-item', {hasText: 'Settings'}).click();
            const optimize = page.getByRole('switch', {
                name: 'PDF Save As',
                exact: true,
            });
            if ((await optimize.getAttribute('aria-checked')) !== 'true') {
                await optimize.click();
            }
            await expect.poll(() => optimize.getAttribute('aria-checked')).toBe('true');
            await page.waitForFunction(
                () => JSON.parse(localStorage.getItem('evb-viewer:browser:settings') ?? '{}').optimizePdfOnSaveAs === true,
            );
            await openPdfFromChooser(page, {
                name: 'lossless-frontier.pdf',
                mimeType: 'application/pdf',
                buffer: original,
            });
            await page.locator('.page_container--rendered canvas').first().waitFor();
            await addNote(page, 'Accepted staged frontier', {
                x: 200,
                y: 220,
            });
            await page.evaluate(`(async () => {
                const {getDocumentFilesCapability} = await import('/_nuxt/utils/platformDocuments.ts');
                const {browserDocumentStore: store} = await import('/_nuxt/platform/browserDocumentStore.ts');
                const capability = getDocumentFilesCapability();
                const saveAs = capability.savePdfAs.bind(capability);
                capability.savePdfAs = async (working, options, revision) => {
                    Reflect.set(window, '__qp2FrontierSize', (await store.stat(options?.stagedOutput?.path ?? working)).size);
                    Reflect.set(window, '__qp2HasStage', Boolean(options?.stagedOutput));
                    Reflect.set(window, '__qp2OptimizeRequested', options?.optimizeLossless);
                    return saveAs(working, options, revision);
                };
            })()`);
            const downloaded = page.waitForEvent('download');
            await page
                .getByRole('button', {
                    name: 'Save options',
                    exact: true,
                })
                .click();
            await page.getByRole('menuitem', {name: /^Save As/u}).click();
            await (await downloaded).saveAs(savedPath);
            const saved = readFileSync(savedPath);
            expect(await page.evaluate(() => Reflect.get(window, '__qp2OptimizeRequested'))).toBe(true);
            expect(saved.toString('latin1')).toMatch(/\/Linearized\s/u);
            expect(saved.length).toBeLessThan(await page.evaluate(() => Number(Reflect.get(window, '__qp2FrontierSize'))));
            expect(await page.evaluate(() => Reflect.get(window, '__qp2HasStage'))).toBe(true);
            const check = await runDesktopQpdfWasm(
                {command: 'check', inputPath: savedPath},
                {
                    allowedExitCodes: [0],
                    commandLabel: 'qpdf(browser-saveas-check)',
                },
            );
            expect(check.exitCode, check.stderr).toBe(0);
            const reopened = await PDFDocument.load(saved);
            expect(reopened.getPageCount()).toBe(1);
            expect(noteTexts(reopened)).toContain('Accepted staged frontier');
            writeFileSync(
                resolve(process.cwd(), '.devkit/qp2-saveas-evidence.json'),
                JSON.stringify(
                    {
                        sourceBytes: original.length,
                        frontierBytes: await page.evaluate(() => Number(Reflect.get(window, '__qp2FrontierSize'))),
                        savedBytes: saved.length,
                        sourceSha256: createHash('sha256').update(original).digest('hex'),
                        savedSha256: createHash('sha256').update(saved).digest('hex'),
                        qpdf: {
                            status: check.exitCode,
                            stdout: check.stdout,
                            stderr: check.stderr,
                        },
                    },
                    null,
                    2,
                ),
            );
            const reopenedPage = await lifecycle.browser.newPage();
            await openPdfFromChooser(reopenedPage, savedPath);
            await expect.poll(() => reopenedPage.locator('.textLayer').first().innerText()).toContain('Lossless frontier fixture');
            await reopenedPage.close();
            await addNote(page, 'After optimized adoption', {
                x: 300,
                y: 320,
            });
            const nextDownload = page.waitForEvent('download');
            await page
                .getByRole('button', {
                    name: 'Save',
                    exact: true,
                })
                .click();
            await (await nextDownload).saveAs(savedPath);
            const next = await PDFDocument.load(readFileSync(savedPath));
            expect(noteTexts(next)).toEqual(new Set(['Accepted staged frontier', 'After optimized adoption']));
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }, 120_000);
});
