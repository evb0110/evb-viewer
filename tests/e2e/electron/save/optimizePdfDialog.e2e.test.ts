import { execFile } from 'node:child_process';
import { copyFileSync, existsSync, mkdtempSync, readFileSync, rmSync, statSync, mkdirSync, writeFileSync } from 'node:fs';
import { basename, join, resolve } from 'node:path';
import { promisify } from 'node:util';
import { PDFDocument, PDFName, PDFString } from 'pdf-lib';
import { renderPdfCanvasFidelityMetrics } from '@tests/helpers/renderPdfCanvasFidelityMetrics';
import { afterEach, describe, expect, it } from 'vitest';
import type { Page } from 'puppeteer-core';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import { startElectronE2ESession, type IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import { writeDesktopEngineHoldHook } from '@tests/e2e/electron/helpers/pageOpsWorkerHook';
import { activateMenuItemAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import { openPdfInApp, waitForActiveDocumentSource, waitForViewerInteractive } from '@tests/e2e/electron/helpers/viewerCore';

const execFileAsync = promisify(execFile);
const TIMEOUT_MS = 120_000;
const SCAN_FIXTURE = resolve('tests/fixtures/optimize-searchable-ccitt.pdf');

const DIALOG = '[role="dialog"]';
const inDialog = (testId: string) => `${DIALOG} [data-testid="${testId}"]`;

/** Opens Optimize PDF from the application menu and waits for its inspection to settle. */
async function openOptimizeDialog(page: Page) {
    await activateMenuItemAsUser(page, { id: 'optimize-pdf' });
    await page.waitForSelector(inDialog('optimize-pdf-dialog'), { visible: true });
    await page.waitForFunction(
        () => {
            const composition = document.querySelector('[data-testid="optimize-pdf-composition"]')?.textContent ?? '';
            return !composition.includes('Analyzing contents');
        },
        { timeout: TIMEOUT_MS },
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
        { description: `Optimize PDF preset ${preset}` },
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
        { description },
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
        { timeout: TIMEOUT_MS },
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
        { timeout: TIMEOUT_MS },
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

const readReadySizes = (page: Page) =>
    page.$eval(inDialog('optimize-pdf-ready-sizes'), (element) =>
        Array.from(element.children)
            .map((child) => child.textContent?.trim() ?? '')
            .filter(Boolean)
            .join(' '),
    );

async function listImages(path: string) {
    const pdfimages = resolveExternalPdfOracle('pdfimages');
    const { stdout } = await execFileAsync(pdfimages, ['-list', path]);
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
    let extraCleanupDirs: string[] = [];

    afterEach(async (context) => {
        if (context.task.result?.state === 'fail') {
            await session?.captureFailureArtifacts(context.task.name);
        }
        await session?.stop();
        session = null;
        for (const directory of extraCleanupDirs) {
            rmSync(directory, { recursive: true, force: true });
        }
        extraCleanupDirs = [];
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

    async function openFixture(source: string, extraEnv: Record<string, string> = {}) {
        scratch = mkdtempSync(resolve('.devkit/optimize-dialog-'));
        const inputPath = join(scratch, basename(source));
        const outputPath = join(scratch, 'document-optimized.pdf');
        copyFileSync(source, inputPath);
        session = await startElectronE2ESession(`e2e-optimize-dialog-${Date.now()}`, {
            clean: true,
            extraEnv: {
                EVB_E2E_SAVE_DIALOG_PATH: outputPath,
                ...extraEnv,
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
        mkdirSync(evidence, { recursive: true });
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
        const parentTree = pdf.context.register(pdf.context.obj({ Nums: [0, [figure]] }));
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
                XObject: { Scan: image.ref },
                Properties: { Hidden: layer },
            }),
        );
        page.node.set(
            PDFName.of('Contents'),
            pdf.context.register(
                pdf.context.flateStream('/Figure <</MCID 0>> BDC /OC /Hidden BDC q 200 0 0 218 0 0 cm /Scan Do Q EMC EMC'),
            ),
        );
        pdf.catalog.set(PDFName.of('StructTreeRoot'), root);
        pdf.catalog.set(PDFName.of('MarkInfo'), pdf.context.obj({ Marked: true }));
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
        const { page: appPage, inputPath, outputPath } = await openFixture(fixturePath);
        const original = readFileSync(inputPath);
        await optimizeAsUser(appPage, 'Compact', outputPath);
        await appPage.screenshot({ path: join(evidence, 'saved-hidden-layer.png') });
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

    // JOB-05, UI-05: Esc during a run only hides the dialog. The run goes on in
    // the pane's activity row; Details reveals the same run, and once its copy
    // is ready behind the hidden dialog, the menu command shows that copy
    // instead of starting over. The dialog's edges never move.
    it('hides a running Optimize to the pane activity row and reveals the same run and its copy', async () => {
        const fixtureDir = mkdtempSync(resolve('.devkit/optimize-session-'));
        extraCleanupDirs.push(fixtureDir);
        const fixturePath = join(fixtureDir, 'many-scans.pdf');
        const armedPath = join(fixtureDir, 'optimize-armed');
        const heldPath = join(fixtureDir, 'optimize-held');
        const releasedPath = join(fixtureDir, 'optimize-released');
        // Hold the `evb-engine` optimize result boundary until the hide/reveal/Escape
        // cycle finishes, so fast multi-core hosts cannot complete before Escape hides
        // the re-opened dialog.
        const holdEnv = writeDesktopEngineHoldHook(join(fixtureDir, 'hold-optimize.cjs'), {
            armedPath,
            heldPath,
            releasedPath,
            operations: ['optimize'],
            consumeArmed: true,
            onlyOnSuccess: true,
        });
        const jpeg = readFileSync(resolve('tests/fixtures/electron/early-print/breviary-1677-rubrics.jpg'));
        const pdf = await PDFDocument.create();
        for (let index = 0; index < 8; index += 1) {
            const image = await pdf.embedJpg(jpeg);
            pdf.addPage([200, 218]).drawImage(image, { x: 0, y: 0, width: 200, height: 218 });
        }
        writeFileSync(fixturePath, await pdf.save());
        const { page, outputPath } = await openFixture(fixturePath, holdEnv);
        const row = '.document-activity-row[data-activity-kind="optimize"]';
        // Measured once the open animation's scale has settled.
        const dialogEdges = () =>
            page.$eval(DIALOG, async (element) => {
                await Promise.all(element.getAnimations().map((animation) => animation.finished));
                const rect = element.getBoundingClientRect();
                return { left: Math.round(rect.left), right: Math.round(rect.right) };
            });
        const tabIsBusy = () => page.evaluate(() => Boolean(document.querySelector('.tab.is-active.is-busy')));
        const activeTabSpinnerContent = () =>
            page.evaluate(() => {
                const closeButton = document.querySelector('.tab.is-active .tab-close');
                return closeButton ? getComputedStyle(closeButton, '::before').content : null;
            });

        await openOptimizeDialog(page);
        const edges = await dialogEdges();
        await choosePresetAsUser(page, 'Compact');
        writeFileSync(armedPath, 'hold optimize result');
        await clickDialogButtonAsUser(page, 'optimize-pdf-submit', 'Optimize in Optimize PDF');
        await page.waitForSelector(inDialog('optimize-pdf-progress'), { visible: true });
        // While the dialog is open, it owns the progress indicator: no duplicate chip row and no spinning submit button.
        expect(await page.$(row)).toBeNull();
        expect(await page.$(inDialog('optimize-pdf-submit'))).toBeNull();
        expect(await activeTabSpinnerContent()).toBe('none');

        await clickDialogButtonAsUser(page, 'optimize-pdf-hide', 'Hide in Optimize PDF');
        await page.waitForSelector(inDialog('optimize-pdf-dialog'), { hidden: true });
        await page.waitForSelector(`${row} .document-activity-cancel`, { visible: true, timeout: TIMEOUT_MS });
        expect(await tabIsBusy()).toBe(true);
        expect(await activeTabSpinnerContent(), 'active tab shows no duplicate spinner while its pane chip is visible').toBe('none');

        await clickFoundAsUser(
            page,
            (selector: string) => document.querySelector<HTMLElement>(selector),
            `${row} .document-activity-open`,
            {
                description: 'Details in the Optimize activity row',
            },
        );
        await page.waitForSelector(inDialog('optimize-pdf-progress'), { visible: true });
        expect(await dialogEdges()).toEqual(edges);

        await page.keyboard.press('Escape');
        await page.waitForSelector(inDialog('optimize-pdf-dialog'), { hidden: true });
        writeFileSync(releasedPath, 'release optimize result');
        await page.waitForFunction(
            (selector: string) => document.querySelector(selector)?.textContent?.includes('Optimized copy ready') === true,
            { timeout: TIMEOUT_MS },
            row,
        );
        expect(await page.$(`${row} .document-activity-cancel`)).toBeNull();
        expect(await tabIsBusy(), 'a ready copy is no running job').toBe(false);
        expect(existsSync(outputPath), 'a hidden run writes nothing').toBe(false);

        await activateMenuItemAsUser(page, { id: 'optimize-pdf' });
        await page.waitForSelector(inDialog('optimize-pdf-ready'), { visible: true });
        expect(await readReadySizes(page)).toMatch(/\d+% smaller/u);
        expect(await page.$(row), 'the open dialog shows its own copy').toBeNull();
        expect(await dialogEdges()).toEqual(edges);
        await clickDialogButtonAsUser(page, 'optimize-pdf-inspect-toggle', 'Inspect sample in Optimize PDF');
        expect(await dialogEdges()).toEqual(edges);
        await clickDialogButtonAsUser(page, 'optimize-pdf-adjust', 'Adjust settings in Optimize PDF');
        await page.waitForSelector(inDialog('optimize-pdf-submit'), { visible: true });
        expect(await dialogEdges()).toEqual(edges);
        await page.screenshot({ path: join(scratch!, 'optimize-session-adjust.png') });
    });

    // T3: emitted PDF bytes remain usable. I1: a no-op gives defined feedback.
    // Lossless re-encodes the CCITT pages as JBIG2 and keeps every pixel. On
    // that compact copy Lossless finds nothing more: the notice says so and its
    // one-click action switches to High quality and runs it. Neither run writes
    // anything before Save Copy…, and the compact copy is never replaced.
    it('saves a lossless copy of the searchable CCITT scan, then explains why its compact copy cannot shrink further', async () => {
        const { page, inputPath, outputPath } = await openFixture(SCAN_FIXTURE);
        const original = readFileSync(inputPath);
        const pdftotext = resolveExternalPdfOracle('pdftotext');
        const { stdout: text } = await execFileAsync(pdftotext, [inputPath, '-']);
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
        const { stdout: compactText } = await execFileAsync(pdftotext, [outputPath, '-']);
        for (const number of [1, 2, 3]) {
            expect(compactText).toContain(`Synthetic searchable scan page ${number}`);
        }
        // Lossless keeps every scan at its own pixel size and resolution.
        expect((await listImages(outputPath)).map(({ width, height, bpc, xPpi }) => ({ width, height, bpc, xPpi }))).toEqual(
            sourceImages.map(({ width, height, bpc, xPpi }) => ({ width, height, bpc, xPpi })),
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
        await page.screenshot({ path: join(scratch!, 'compact-notice.png') });
        expect(readFileSync(outputPath)).toEqual(compact);

        // Black and white does re-encode these pages: it stages a Ready copy
        // without touching the open compact copy until Save Copy….
        await choosePresetAsUser(page, 'Black and white scan');
        expect(await runOptimizeAsUser(page)).toBe('ready');
        expect(readFileSync(outputPath), 'Optimize opens no Save dialog and writes nothing').toEqual(compact);
        // Closing the dialog discards the staged copy; nothing was saved.
        await page.keyboard.press('Escape');
        await page.waitForSelector(inDialog('optimize-pdf-dialog'), { hidden: true });
        await waitForActiveDocumentSource(page, outputPath);
        expect(readFileSync(outputPath)).toEqual(compact);
        expect(readFileSync(inputPath)).toEqual(original);
    });
});
