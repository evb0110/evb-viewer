import {execFile} from 'node:child_process';
import {copyFileSync, existsSync, mkdtempSync, readFileSync, rmSync, statSync, mkdirSync, writeFileSync} from 'node:fs';
import {basename, join, resolve} from 'node:path';
import {promisify} from 'node:util';
import {PDFDocument, PDFName, PDFString} from 'pdf-lib';
import {renderPdfCanvasFidelityMetrics} from '@tests/helpers/renderPdfCanvasFidelityMetrics';
import {afterEach, describe, expect, it} from 'vitest';
import type {Page} from 'puppeteer-core';
import {
    observeOptimizeDraft,
    readOptimizeDraftPixels,
    readOptimizeDraftProbe,
    releaseFirstOptimizeDraftEncode,
} from '@tests/helpers/observeOptimizeDraft';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
import {readPdfMetadataWithQpdf} from '@tests/e2e/electron/helpers/fixtures';
import {startElectronE2ESession, type IElectronE2ESession} from '@tests/e2e/electron/helpers/startElectronE2ESession';
import {readToolbarPageIndicator} from '@tests/e2e/electron/helpers/toolbarPageIndicator';
import {activateMenuItemAsUser, clickAsUser, clickFoundAsUser} from '@tests/e2e/electron/helpers/userInput';
import {
    openPdfInApp,
    waitForActiveDocumentSource,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';

const execFileAsync = promisify(execFile);
const TIMEOUT_MS = 120_000;
const SCAN_FIXTURE = resolve('tests/fixtures/optimize-searchable-ccitt.pdf');
const COLOR_FIXTURE = resolve('landing/recorder/documents/noldeke-1880-raw-scan.pdf');
const TYPESET_PHOTO_FIXTURE = resolve('tests/fixtures/optimize-typeset-photo.pdf');

const DIALOG = '[role="dialog"]';
const inDialog = (testId: string) => `${DIALOG} [data-testid="${testId}"]`;

/** Opens Optimize PDF from the application menu and waits for its inspection to settle. */
async function openOptimizeDialog(page: Page) {
    await activateMenuItemAsUser(page, {id: 'optimize-pdf'});
    await page.waitForSelector(inDialog('optimize-pdf-dialog'), {visible: true});
    await page.waitForFunction(
        () => {
            const composition = document.querySelector('[data-testid="optimize-pdf-composition"]')?.textContent ?? '';
            return !composition.includes('Analyzing contents');
        },
        {timeout: TIMEOUT_MS},
    );
}

async function choosePresetAsUser(page: Page, preset: string) {
    await clickFoundAsUser(
        page,
        (label: string) =>
            Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"] [data-slot="item"]')).find((item) =>
                item.querySelector('[data-slot="label"]')?.textContent?.trim().startsWith(label),
            ),
        preset,
        {description: `Optimize PDF preset ${preset}`},
    );
    expect(await readSelectedPreset(page)).toBe(preset);
}

/** The label of the preset card whose radio is checked, without its Recommended badge. */
function readSelectedPreset(page: Page) {
    return page.evaluate(() => {
        const item = Array.from(document.querySelectorAll('[role="dialog"] [data-slot="item"]')).find(
            (candidate) => candidate.querySelector('[role="radio"]')?.getAttribute('aria-checked') === 'true',
        );
        const label = item?.querySelector('[data-slot="label"]')?.cloneNode(true);
        if (!(label instanceof HTMLElement)) {
            return null;
        }
        label.querySelector('[data-testid="optimize-pdf-recommended"]')?.remove();
        return label.textContent?.trim() ?? null;
    });
}

async function clickDialogButtonAsUser(page: Page, testId: string, description: string) {
    await clickFoundAsUser(
        page,
        (id: string) => document.querySelector<HTMLButtonElement>(`[role="dialog"] [data-testid="${id}"]:not([disabled])`),
        testId,
        {description},
    );
}

/**
 * Clicks Optimize and waits for the run to end: a Ready card with the staged
 * copy, or a notice explaining why there is none. A failure toast ends it too.
 */
async function runOptimizeAsUser(page: Page): Promise<'ready' | 'notice'> {
    await clickDialogButtonAsUser(page, 'optimize-pdf-submit', 'Optimize in Optimize PDF');
    return waitForOptimizeOutcome(page);
}

async function waitForOptimizeOutcome(page: Page): Promise<'ready' | 'notice'> {
    await page.waitForFunction(
        () =>
            !document.querySelector('[data-testid="optimize-pdf-progress"]') &&
            (document.querySelector('[data-testid="optimize-pdf-ready"]') ||
                document.querySelector('[data-testid="optimize-pdf-notice"]') ||
                document.querySelector('.app-toast-failure')),
        {timeout: TIMEOUT_MS},
    );
    return (await page.$(inDialog('optimize-pdf-ready'))) ? 'ready' : 'notice';
}

async function readNotice(page: Page) {
    return page.$eval(inDialog('optimize-pdf-notice'), (element) => element.textContent?.trim() ?? '');
}

/** Clicks Save Copy… on the Ready card and waits for the saved (or failed) toast. */
async function saveCopyAsUser(page: Page) {
    await clickDialogButtonAsUser(page, 'optimize-pdf-save-copy', 'Save Copy… in Optimize PDF');
    await page.waitForFunction(
        () =>
            Array.from(document.querySelectorAll('.app-toast')).some(
                (toast) => toast.textContent?.includes('Optimized PDF saved') || toast.classList.contains('app-toast-failure'),
            ),
        {timeout: TIMEOUT_MS},
    );
}

/**
 * Optimizes with `preset` and saves the Ready copy. Optimize itself must not
 * ask where to save or write anything: only Save Copy… does.
 */
async function optimizeAsUser(page: Page, preset: string, outputPath: string) {
    await openOptimizeDialog(page);
    await choosePresetAsUser(page, preset);
    const outcome = await runOptimizeAsUser(page);
    const notice = outcome === 'notice' ? await readNotice(page).catch(() => '') : '';
    expect(outcome, `${preset} must stage a smaller copy; notice: ${notice}`).toBe('ready');
    expect(existsSync(outputPath), 'Optimize writes nothing before Save Copy…').toBe(false);
    await saveCopyAsUser(page);
}

/** Moves the JPEG quality slider with the arrow keys until it reads `quality`. */
async function setQualityAsUser(page: Page, quality: number) {
    const thumb = `${DIALOG} [role="slider"]`;
    await clickAsUser(page, thumb);
    const read = () => page.$eval(inDialog('optimize-pdf-quality-value'), (element) => Number(element.textContent?.trim()));
    for (let step = 0; step < 100 && (await read()) !== quality; step += 1) {
        await page.keyboard.press((await read()) > quality ? 'ArrowLeft' : 'ArrowRight');
    }
    expect(await read()).toBe(quality);
}

const readReadySizes = (page: Page) =>
    page.$eval(inDialog('optimize-pdf-ready-sizes'), (element) =>
        Array.from(element.children)
            .map((child) => child.textContent?.trim() ?? '')
            .filter(Boolean)
            .join(' '),
    );

async function listImages(path: string) {
    const pdfimages = resolveExternalPdfOracle('pdfimages');
    const {stdout} = await execFileAsync(pdfimages, ['-list', path]);
    return stdout
        .split('\n')
        .filter((line) => /^\s*\d+\s+\d+\s+image\s/u.test(line))
        .map((line) => {
            const fields = line.trim().split(/\s+/u);
            return {
                page: Number(fields[0]),
                width: Number(fields[3]),
                height: Number(fields[4]),
                bpc: Number(fields[7]),
                encoding: fields[8] ?? '',
                xPpi: Number(fields[12]),
            };
        });
}

function expectDisplayedBytes(label: string, bytes: number) {
    const match = label.match(/([\d.]+)\s*(B|KB|MB|GB|TB)\b/u);
    expect(match, `a readable byte size in ${JSON.stringify(label)}`).not.toBeNull();
    const [, value = '', unit = ''] = match!;
    const divisor = 1024 ** ['B', 'KB', 'MB', 'GB', 'TB'].indexOf(unit);
    const precision = value.split('.')[1]?.length ?? 0;
    expect(Number(value), `displayed size ${label} must describe the saved bytes`).toBeCloseTo(bytes / divisor, precision);
}

const readStatusSize = (page: Page) =>
    page.$eval(
        '#editor-global-status-host .status-bar-metrics',
        (element) =>
            Array.from(element.querySelectorAll('.status-bar-item'))
                .find((item) => item.textContent?.trim().startsWith('Size:'))
                ?.textContent?.trim() ?? '',
    );

describe('Optimize PDF stages a smaller copy and saves it from Save Copy…', () => {
    let session: IElectronE2ESession | null = null;
    let scratch: string | null = null;

    afterEach(async (context) => {
        if (context.task.result?.state === 'fail') {
            await session?.captureFailureArtifacts(context.task.name);
        }
        await session?.stop();
        session = null;
        if (scratch && context.task.result?.state !== 'fail') {
            rmSync(scratch, {
                recursive: true,
                force: true,
            });
        } else if (scratch) {
            console.log(`[Optimize PDF evidence] ${scratch}`);
        }
        scratch = null;
    });

    async function openFixture(source: string) {
        scratch = mkdtempSync(resolve('.devkit/optimize-dialog-'));
        const inputPath = join(scratch, basename(source));
        const outputPath = join(scratch, 'document-optimized.pdf');
        copyFileSync(source, inputPath);
        session = await startElectronE2ESession(`e2e-optimize-dialog-${Date.now()}`, {
            clean: true,
            extraEnv: {
                EVB_E2E_SAVE_DIALOG_PATH: outputPath,
                EVB_PDF_IMAGE_COMBINE_ENABLE: '1',
            },
        });
        await openPdfInApp(session.page, inputPath, TIMEOUT_MS);
        await waitForViewerInteractive(session.page, TIMEOUT_MS);
        return {
            page: session.page,
            inputPath,
            outputPath,
        };
    }

    it('keeps a Figure and its default OFF layer connected after Optimize saves a smaller JPEG copy', async () => {
        const evidence = resolve('.devkit/fixes16/evidence/optimize-semantic');
        mkdirSync(evidence, {recursive: true});
        const fixturePath = join(evidence, 'semantic-scan.pdf');
        const pdf = await PDFDocument.create();
        const page = pdf.addPage([200, 218]);
        const image = await pdf.embedJpg(readFileSync(resolve('tests/fixtures/electron/early-print/breviary-1677-rubrics.jpg')));
        const layer = pdf.context.register(
            pdf.context.obj({
                Type: 'OCG',
                Name: PDFString.of('Hidden scan'),
            }),
        );
        const root = pdf.context.nextRef();
        const figure = pdf.context.register(
            pdf.context.obj({
                Type: 'StructElem',
                S: 'Figure',
                P: root,
                Pg: page.ref,
                K: 0,
                Alt: PDFString.of('Scan image'),
            }),
        );
        const parentTree = pdf.context.register(pdf.context.obj({Nums: [0, [figure]]}));
        pdf.context.assign(
            root,
            pdf.context.obj({
                Type: 'StructTreeRoot',
                K: [figure],
                ParentTree: parentTree,
            }),
        );
        page.node.set(PDFName.of('StructParents'), pdf.context.obj(0));
        page.node.set(
            PDFName.of('Resources'),
            pdf.context.obj({
                XObject: {Scan: image.ref},
                Properties: {Hidden: layer},
            }),
        );
        page.node.set(
            PDFName.of('Contents'),
            pdf.context.register(
                pdf.context.flateStream('/Figure <</MCID 0>> BDC /OC /Hidden BDC q 200 0 0 218 0 0 cm /Scan Do Q EMC EMC'),
            ),
        );
        pdf.catalog.set(PDFName.of('StructTreeRoot'), root);
        pdf.catalog.set(PDFName.of('MarkInfo'), pdf.context.obj({Marked: true}));
        pdf.catalog.set(
            PDFName.of('OCProperties'),
            pdf.context.obj({
                OCGs: [layer],
                D: {
                    OFF: [layer],
                    Order: [layer],
                },
            }),
        );
        writeFileSync(fixturePath, await pdf.save());
        const {page: appPage, inputPath, outputPath} = await openFixture(fixturePath);
        const original = readFileSync(inputPath);
        await optimizeAsUser(appPage, 'Compact', outputPath);
        await appPage.screenshot({path: join(evidence, 'saved-hidden-layer.png')});
        expect(existsSync(outputPath)).toBe(true);
        expect(statSync(outputPath).size).toBeLessThan(original.length);
        await waitForActiveDocumentSource(appPage, outputPath, TIMEOUT_MS);
        await waitForViewerInteractive(appPage, TIMEOUT_MS);
        const hidden = await renderPdfCanvasFidelityMetrics(outputPath);
        const shown = await renderPdfCanvasFidelityMetrics(outputPath, 1, true);
        expect(hidden.meanLuminance).toBeGreaterThan(254);
        expect(shown.meanLuminance).toBeLessThan(245);
        const saved = await PDFDocument.load(readFileSync(outputPath));
        expect(saved.catalog.has(PDFName.of('StructTreeRoot'))).toBe(true);
        expect(saved.getPage(0).node.has(PDFName.of('StructParents'))).toBe(true);
        expect(readFileSync(inputPath)).toEqual(original);
        copyFileSync(outputPath, join(evidence, 'optimized.pdf'));
    });

    // T3: emitted PDF bytes remain usable. I1: a no-op gives defined feedback.
    // Lossless re-encodes the CCITT pages as JBIG2 and keeps every pixel. On
    // that compact copy Lossless finds nothing more: the notice says so and its
    // one-click action switches to High quality and runs it. Neither run writes
    // anything before Save Copy…, and the compact copy is never replaced.
    it(
        'saves a lossless copy of the searchable CCITT scan, then explains why its compact copy cannot shrink further',
        async () => {
            const {page, inputPath, outputPath} = await openFixture(SCAN_FIXTURE);
            const original = readFileSync(inputPath);
            const pdftotext = resolveExternalPdfOracle('pdftotext');
            const {stdout: text} = await execFileAsync(pdftotext, [inputPath, '-']);
            for (const number of [1, 2, 3]) {
                expect(text).toContain(`Synthetic searchable scan page ${number}`);
            }
            const initialStatus = await readStatusSize(page);
            expectDisplayedBytes(initialStatus, original.length);
            const sourceImages = await listImages(inputPath);
            expect(sourceImages.map((image) => image.encoding)).toEqual(['ccitt', 'ccitt', 'ccitt']);

            await openOptimizeDialog(page);
            const composition = await page.$eval(inDialog('optimize-pdf-composition'), (element) => element.textContent ?? '');
            expect(composition, 'desktop inspection reads the 1-bit scan').toContain('3 1-bit');
            expect(composition).toContain('~400 DPI');
            expect(await readSelectedPreset(page), 'Optimize starts lossless').toBe('Lossless');
            expect(await runOptimizeAsUser(page)).toBe('ready');
            expect(existsSync(outputPath), 'Optimize writes nothing before Save Copy…').toBe(false);
            const readySizes = await readReadySizes(page);
            expect(readySizes).toMatch(/\d+% smaller/u);
            expectDisplayedBytes(readySizes.split('→')[0]!, original.length);
            expect(await page.$eval(inDialog('optimize-pdf-diagnostics'), (element) => element.textContent ?? '')).toContain(
                '3 images optimized losslessly',
            );
            await saveCopyAsUser(page);
            expect(await page.$eval('.app-toast', (element) => element.textContent ?? '')).toContain('Optimized PDF saved');
            expect(existsSync(outputPath), 'the Lossless copy is written').toBe(true);
            const compact = readFileSync(outputPath);
            expect(compact.length).toBeLessThan(original.length);
            expectDisplayedBytes(readySizes.split('→')[1]!, compact.length);
            const {stdout: compactText} = await execFileAsync(pdftotext, [outputPath, '-']);
            for (const number of [1, 2, 3]) {
                expect(compactText).toContain(`Synthetic searchable scan page ${number}`);
            }
            // Lossless keeps every scan at its own pixel size and resolution.
            expect((await listImages(outputPath)).map(({width, height, bpc, xPpi}) => ({width, height, bpc, xPpi}))).toEqual(
                sourceImages.map(({width, height, bpc, xPpi}) => ({width, height, bpc, xPpi})),
            );
            await waitForActiveDocumentSource(page, outputPath, TIMEOUT_MS);
            await waitForViewerInteractive(page, TIMEOUT_MS);
            expect(readFileSync(inputPath)).toEqual(original);

            // The compact copy has nothing more to give losslessly.
            await openOptimizeDialog(page);
            expect(await readSelectedPreset(page)).toBe('Lossless');
            expect(await runOptimizeAsUser(page)).toBe('notice');
            const losslessNotice = await readNotice(page);
            expect(losslessNotice).toContain('No smaller copy with these settings');
            expect(losslessNotice).toContain('Lossless optimization found nothing to remove. Compressing images can shrink this file.');
            expect(await page.$eval(inDialog('optimize-pdf-notice-action'), (element) => element.textContent?.trim())).toBe(
                'Try High quality (300 DPI)',
            );
            expect(readFileSync(outputPath), 'a run with no smaller copy writes nothing').toEqual(compact);

            // One click switches to High quality and runs it.
            await clickDialogButtonAsUser(page, 'optimize-pdf-notice-action', 'Try High quality (300 DPI)');
            expect(await waitForOptimizeOutcome(page)).toBe('notice');
            expect(await readSelectedPreset(page)).toBe('High quality');
            const highQualityNotice = await readNotice(page);
            expect(highQualityNotice).toContain('No smaller copy with these settings');
            expect(highQualityNotice).toContain('This PDF is already as compact as these settings can make it.');
            expect(await page.$eval(inDialog('optimize-pdf-notice-action'), (element) => element.textContent?.trim())).toBe(
                'Customize settings',
            );
            await page.screenshot({path: join(scratch!, 'compact-notice.png')});
            expect(readFileSync(outputPath)).toEqual(compact);

            // Black and white does re-encode these pages: it stages a Ready copy
            // without touching the open compact copy until Save Copy….
            await choosePresetAsUser(page, 'Black and white scan');
            expect(await runOptimizeAsUser(page)).toBe('ready');
            expect(readFileSync(outputPath), 'Optimize opens no Save dialog and writes nothing').toEqual(compact);
            // Closing the dialog discards the staged copy; nothing was saved.
            await page.keyboard.press('Escape');
            await page.waitForSelector(inDialog('optimize-pdf-dialog'), {hidden: true});
            await waitForActiveDocumentSource(page, outputPath);
            expect(readFileSync(outputPath)).toEqual(compact);
            expect(readFileSync(inputPath)).toEqual(original);
        },
        TIMEOUT_MS * 3,
    );

    // The Customize panel: a 300 DPI cap with a lower JPEG quality, then Keep
    // original, each staged without a Save dialog; the sample preview shows
    // the page before and after, and Save Copy… saves the staged copy.
    it(
        'saves a copy made with custom 300 DPI and Keep original settings and a lower JPEG quality',
        async () => {
            const {page, inputPath, outputPath} = await openFixture(COLOR_FIXTURE);
            const original = readFileSync(inputPath);
            const sourceImages = await listImages(inputPath);
            expect(sourceImages).toHaveLength(4);

            await openOptimizeDialog(page);
            await choosePresetAsUser(page, 'High quality');
            await clickDialogButtonAsUser(page, 'optimize-pdf-custom-toggle', 'Customize settings');
            await page.waitForSelector(inDialog('optimize-pdf-custom-settings'), {visible: true});
            await clickDialogButtonAsUser(page, 'optimize-pdf-dpi-300', '300 DPI');
            await setQualityAsUser(page, 60);
            await page.waitForSelector(inDialog('optimize-pdf-custom-badge'), {visible: true});
            expect(await page.$eval(inDialog('optimize-pdf-dpi-300'), (element) => element.getAttribute('aria-pressed'))).toBe('true');

            expect(await runOptimizeAsUser(page), await readNotice(page).catch(() => 'no notice')).toBe('ready');
            expect(existsSync(outputPath), 'Optimize opens no Save dialog and writes nothing').toBe(false);
            const capped = await readReadySizes(page);
            expectDisplayedBytes(capped.split('→')[0]!, original.length);
            expect(capped).toMatch(/\d+% smaller/u);
            expect(await page.$eval(inDialog('optimize-pdf-diagnostics'), (element) => element.textContent ?? '')).toContain(
                '4 images compressed',
            );

            // Back to the settings, which keep the choices; Keep original this time.
            await clickDialogButtonAsUser(page, 'optimize-pdf-adjust', 'Adjust settings');
            await page.waitForSelector(inDialog('optimize-pdf-ready'), {hidden: true});
            expect(await page.$eval(inDialog('optimize-pdf-quality-value'), (element) => element.textContent?.trim())).toBe('60');
            await clickDialogButtonAsUser(page, 'optimize-pdf-dpi-original', 'Keep original');
            expect(await page.$eval(inDialog('optimize-pdf-dpi-original'), (element) => element.getAttribute('aria-pressed'))).toBe('true');
            expect(await runOptimizeAsUser(page), await readNotice(page).catch(() => 'no notice')).toBe('ready');
            expect(existsSync(outputPath), 'Optimize opens no Save dialog and writes nothing').toBe(false);
            const readySizes = await readReadySizes(page);
            expectDisplayedBytes(readySizes.split('→')[0]!, original.length);

            // Lossy copies with recompressed images open the before/after preview automatically.
            await page.waitForFunction(
                () =>
                    Array.from(
                        document.querySelectorAll<HTMLImageElement>(
                            '[data-testid="optimize-pdf-preview-before"], [data-testid="optimize-pdf-preview-after"]',
                        ),
                    ).filter((image) => image.complete && image.naturalWidth > 0).length === 2,
                {timeout: TIMEOUT_MS},
            );
            await page.screenshot({path: join(scratch!, 'custom-ready-preview.png')});
            expect(existsSync(outputPath), 'previewing writes nothing').toBe(false);

            await saveCopyAsUser(page);
            const toast = await page.$eval('.app-toast', (element) => element.textContent ?? '');
            expect(toast).toContain('Optimized PDF saved');
            expect(existsSync(outputPath), 'Save Copy… writes the staged copy').toBe(true);
            const optimized = readFileSync(outputPath);
            expect(optimized.length).toBeLessThan(original.length);
            expectDisplayedBytes(readySizes.split('→')[1]!, optimized.length);
            expect((await PDFDocument.load(optimized)).getPageCount()).toBe(4);
            await readPdfMetadataWithQpdf(outputPath);
            // Keep original and a cap above the scan's 150 DPI never resample.
            expect((await listImages(outputPath)).map(({width, height, encoding, xPpi}) => ({width, height, encoding, xPpi}))).toEqual(
                sourceImages.map(({width, height, xPpi}) => ({width, height, encoding: 'jpeg', xPpi})),
            );
            await waitForActiveDocumentSource(page, outputPath, TIMEOUT_MS);
            await waitForPdfLoaded(page, TIMEOUT_MS);
            expect(readFileSync(inputPath)).toEqual(original);
        },
        TIMEOUT_MS * 3,
    );

    // T3: optimizing photos on typeset pages preserves searchable text and
    // emits a useful smaller copy. Keeping every text page's image unchanged
    // must fail even if a structural rewrite saves a few bytes.
    it(
        'recompresses a typeset page photo with Balanced while preserving its text',
        async () => {
            const {page, inputPath, outputPath} = await openFixture(TYPESET_PHOTO_FIXTURE);
            const original = readFileSync(inputPath);
            const pdftotext = resolveExternalPdfOracle('pdftotext');
            const pdfimages = resolveExternalPdfOracle('pdfimages');
            const {stdout: originalText} = await execFileAsync(pdftotext, [inputPath, '-']);
            expect(originalText).toContain('A typeset book with a photograph');
            const imageDimensions = async (path: string) => {
                const {stdout} = await execFileAsync(pdfimages, ['-list', path]);
                return stdout
                    .split('\n')
                    .filter((line) => /^\s*\d+\s+\d+\s+image\s/u.test(line))
                    .map((line) => {
                        const fields = line.trim().split(/\s+/u);
                        return [Number(fields[3]), Number(fields[4])];
                    });
            };
            expect(await imageDimensions(inputPath)).toEqual([[1200, 900]]);

            await openOptimizeDialog(page);
            await choosePresetAsUser(page, 'Balanced');
            await clickDialogButtonAsUser(page, 'optimize-pdf-custom-toggle', 'Customize settings');
            await page.evaluate(observeOptimizeDraft);
            const thumb = `${DIALOG} [role="slider"]`;
            await clickAsUser(page, thumb);
            const start = (await (await page.$(thumb))!.boundingBox())!;
            const track = (await (await page.$(`${inDialog('optimize-pdf-quality')} [data-slot="track"]`))!.boundingBox())!;
            const y = start.y + start.height / 2;
            await page.mouse.move(start.x + start.width / 2, y);
            await page.mouse.down();
            await page.mouse.move(track.x + track.width * 0.3, y, {steps: 5});
            await page.mouse.up();
            const draft = inDialog('optimize-pdf-draft');
            await page.waitForSelector(draft, {visible: true});
            await page.waitForFunction(() => Reflect.get(window, '__optimizeDraftProbe')?.qualities.length === 1, {timeout: TIMEOUT_MS});
            await page.keyboard.press('ArrowRight');
            const quality = await page.$eval(thumb, (element) => Number(element.getAttribute('aria-valuenow')));
            expect(await page.$eval(draft, (element) => element.textContent)).toContain('Draft preview · page 1');
            expect(await page.$(inDialog('optimize-pdf-save-copy'))).toBeNull();
            expect((await page.evaluate(readOptimizeDraftProbe)).afterUrls).toEqual([]);
            await page.evaluate(releaseFirstOptimizeDraftEncode);
            const after = `${draft} [data-testid="optimize-pdf-preview-after"]`;
            await page.waitForSelector(after, {visible: true});
            const draftPixels = await page.evaluate(readOptimizeDraftPixels);
            expect(draftPixels).not.toBeNull();
            const settled = await page.evaluate(readOptimizeDraftProbe);
            expect(settled.qualities).toHaveLength(2);
            expect(settled.qualities[0]).not.toBe(quality);
            expect(settled.qualities[1]).toBe(quality);
            expect(settled.afterUrls).toHaveLength(1);
            expect(settled.samples).toBe(1);
            expect(readFileSync(inputPath)).toEqual(original);

            await setQualityAsUser(page, 72);
            await page.waitForSelector(after, {visible: true});
            expect(await page.evaluate(readOptimizeDraftPixels)).not.toEqual(draftPixels);
            expect(await runOptimizeAsUser(page), await readNotice(page).catch(() => 'no notice')).toBe('ready');
            expect(await page.$(draft)).toBeNull();
            expect(existsSync(outputPath)).toBe(false);
            await saveCopyAsUser(page);

            const notice = await page.$eval(
                'body',
                (element) =>
                    element.querySelector('[data-testid="optimize-pdf-notice"]')?.textContent?.trim() ||
                    element.querySelector('.app-toast')?.textContent?.trim() ||
                    '',
            );
            console.log(
                `[Optimize typeset photo] original=${original.length} output=${existsSync(outputPath) ? statSync(outputPath).size : 0}; ${notice}`,
            );
            expect(existsSync(outputPath), `Balanced must save a smaller typeset-photo copy; UI: ${notice}`).toBe(true);
            const optimized = readFileSync(outputPath);
            expect(optimized.length).toBeLessThanOrEqual(original.length * 0.6);
            const {stdout: optimizedText} = await execFileAsync(pdftotext, [outputPath, '-']);
            expect(optimizedText).toBe(originalText);
            expect(await imageDimensions(outputPath)).toEqual([[400, 300]]);
            await readPdfMetadataWithQpdf(outputPath);
            const toast = await page.$eval('.app-toast', (element) => element.textContent ?? '');
            expect(toast).toContain('Optimized PDF saved');
            expect(toast).toMatch(/→.*\(\d+% smaller\)/u);
            const sizes = toast.split('→');
            expect(sizes).toHaveLength(2);
            expectDisplayedBytes(sizes[0]!, original.length);
            expectDisplayedBytes(sizes[1]!, optimized.length);
            await waitForActiveDocumentSource(page, outputPath, TIMEOUT_MS);
            await waitForPdfLoaded(page, TIMEOUT_MS);
            expect(readFileSync(inputPath)).toEqual(original);
        },
        TIMEOUT_MS * 2,
    );

    it(
        'saves a smaller four-page 1-bit scan and displays the optimized copy size',
        async () => {
            const {page, inputPath, outputPath} = await openFixture(COLOR_FIXTURE);
            const original = readFileSync(inputPath);
            const initialStatus = await readStatusSize(page);
            expectDisplayedBytes(initialStatus, original.length);

            await optimizeAsUser(page, 'Black and white scan', outputPath);

            const toast = await page.$eval('.app-toast', (element) => element.textContent ?? '');
            expect(toast).toContain('Optimized PDF saved');
            expect(toast).toMatch(/→.*\(\d+% smaller\)/u);
            expect(existsSync(outputPath), 'the selected optimized-copy path is written').toBe(true);
            const optimized = readFileSync(outputPath);
            expect(optimized.length).toBeLessThan(original.length);
            expect((await PDFDocument.load(optimized)).getPageCount()).toBe(4);
            await readPdfMetadataWithQpdf(outputPath);
            const pdfimages = resolveExternalPdfOracle('pdfimages');
            const {stdout} = await execFileAsync(pdfimages, ['-list', outputPath]);
            const images = stdout
                .split('\n')
                .filter((line) => /^\s*\d+\s+\d+\s+image\s/u.test(line))
                .map((line) => line.trim().split(/\s+/u));
            expect(
                images.map((image) => Number(image[0])),
                'all four pages retain their scan image',
            ).toEqual([1, 2, 3, 4]);
            expect(
                images.map((image) => Number(image[7])),
                'every saved page image is 1-bit',
            ).toEqual([1, 1, 1, 1]);
            console.log(`[Optimize PDF] original=${original.length} optimized=${optimized.length}; ${stdout}`);
            await waitForActiveDocumentSource(page, outputPath, TIMEOUT_MS);
            await waitForPdfLoaded(page, TIMEOUT_MS);
            await expect
                .poll(
                    async () => {
                        const label = await readStatusSize(page);
                        expectDisplayedBytes(label, optimized.length);
                        return label;
                    },
                    {timeout: 15_000},
                )
                .not.toBe(initialStatus);
            expect(await page.$eval('#editor-global-status-host .status-bar-path', (element) => element.textContent)).toContain(
                basename(outputPath),
            );
            expect((await readToolbarPageIndicator(page)).totalPagesText).toContain('4');
            expect(readFileSync(inputPath)).toEqual(original);
        },
        TIMEOUT_MS * 2,
    );
});
