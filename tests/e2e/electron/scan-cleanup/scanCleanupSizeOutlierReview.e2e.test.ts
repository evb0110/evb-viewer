import {mkdtempSync, readFileSync, writeFileSync} from 'node:fs';
import {rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {encode} from 'fast-png';
import {PDFDocument} from 'pdf-lib';
import {describe, expect, it, onTestFinished} from 'vitest';
import type {TScanCleanupDetectionJobState} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {clickAsUser} from '@tests/e2e/electron/helpers/userInput';
import {waitForFunctionInPage} from '@tests/e2e/electron/helpers/pageRuntime';
import {openPdfInApp, waitForPdfLoaded, waitForViewerInteractive} from '@tests/e2e/electron/helpers/viewerCore';
import {type IWorkspaceExposeProbeWindow, readWorkspaceStateValues} from '@tests/e2e/electron/helpers/workspaceExpose';

const sessionFixture = createElectronE2ESessionFixture({sessionName: () => `e2e-scan-cleanup-size-outlier-${Date.now()}`});

// Sheets shaped like the CPA Vol. 3 scans, as the native cohort fixture draws
// them: one landscape sheet size at 150 DPI, spreads meeting at a printed fold.
const WIDTH = 980;
const HEIGHT = 684;
const DPI = 150;
const PAPER = 250;
const INK = 15;
const TEXT_TOP = 44;
const TEXT_BOTTOM = HEIGHT - 44;
const SPREAD_SHEETS = 6;
/** The spread whose left leaf is printed wider than every other leaf. */
const WIDE_LEAF_PAGE = SPREAD_SHEETS;
/** The landscape page printed across the whole sheet. */
const CROSSING_PAGE = SPREAD_SHEETS + 1;

function textBlock(gray: Uint8Array, x1: number, x2: number) {
    // Words of uneven length separated by gaps, on an 18 px baseline grid.
    for (let row = 0, y = TEXT_TOP; y < TEXT_BOTTOM; row += 1, y += 18) {
        for (let x = x1, word = row % 5; x < x2; word += 1) {
            const length = 14 + ((word * 7) % 23);
            for (let px = x; px < Math.min(x + length, x2); px += 1) {
                for (let dy = 0; dy < 3; dy += 1) {
                    gray[(y + dy) * WIDTH + px] = INK;
                }
            }
            x += length + 5;
        }
    }
}

/**
 * A spread with a printed fold and a text block on each leaf, its left block
 * optionally running out to the margin, or one landscape page whose lines
 * cross the whole sheet.
 */
function renderSheet(kind: 'spread' | 'wide-left-leaf' | 'crossing') {
    const gray = new Uint8Array(WIDTH * HEIGHT).fill(PAPER);
    if (kind === 'crossing') {
        textBlock(gray, 60, WIDTH - 60);
    } else {
        const cutter = WIDTH / 2;
        textBlock(gray, kind === 'wide-left-leaf' ? 50 : 150, cutter - 48);
        textBlock(gray, cutter + 48, WIDTH - 150);
        for (let y = 4; y < HEIGHT - 4; y += 1) {
            gray[y * WIDTH + cutter] = 95;
            gray[y * WIDTH + cutter + 1] = 175;
        }
    }
    return encode({width: WIDTH, height: HEIGHT, data: gray, channels: 1, depth: 8});
}

/**
 * A scanned book of spreads on one sheet size. One leaf's crop is far wider
 * than the rest, so it sets the matched width for every page; the last sheet
 * is one landscape page that matching fits onto the leaf-sized page instead.
 * Detection is right about both, so only the review can bring them up.
 */
async function createSizeOutlierScanPdf(path: string) {
    const doc = await PDFDocument.create();
    const images = {
        spread: await doc.embedPng(renderSheet('spread')),
        wide: await doc.embedPng(renderSheet('wide-left-leaf')),
        crossing: await doc.embedPng(renderSheet('crossing')),
    };
    const pageWidth = (WIDTH * 72) / DPI;
    const pageHeight = (HEIGHT * 72) / DPI;
    for (let page = 1; page <= CROSSING_PAGE; page += 1) {
        const image = page === CROSSING_PAGE ? images.crossing : page === WIDE_LEAF_PAGE ? images.wide : images.spread;
        doc.addPage([pageWidth, pageHeight]).drawImage(image, {x: 0, y: 0, width: pageWidth, height: pageHeight});
    }
    writeFileSync(path, await doc.save());
}

/** True once detection has finished and the preview has caught up with the settings. */
function scanCleanupIsReady() {
    const action = document.querySelector<HTMLButtonElement>('.scan-cleanup-toolbar-primary-action');
    return (
        action !== null &&
        !action.disabled &&
        document.querySelector('.scan-cleanup-surface')?.getAttribute('data-detection-status') === 'completed' &&
        !/Building cleanup preview|Preview updating|Updating preview|Reading page images/i.test(document.body.innerText)
    );
}

/** The matched page width the cleaned preview draws its page on, in points. */
function readMatchedCanvasWidth() {
    const width = Number(
        document.querySelector('.uniform-canvas[data-matched-canvas-width-points]')?.getAttribute('data-matched-canvas-width-points'),
    );
    return Number.isFinite(width) && width > 0 ? width : null;
}

function readFindingState() {
    const finding = document.querySelector('[data-page-finding]');
    return {
        findings: document.querySelector('[data-page-findings]')?.getAttribute('data-page-findings') ?? null,
        finding: finding?.getAttribute('data-page-finding') ?? null,
        text: finding?.querySelector('.scan-cleanup-page-findings-body > span')?.textContent?.replace(/\s+/g, ' ').trim() ?? '',
        actions: [...document.querySelectorAll('[data-page-finding-action]')].map((button) => [
            button.getAttribute('data-page-finding-action'),
            button.textContent?.trim(),
        ]),
    };
}

describe('scan cleanup matched-size review', () => {
    it('leads from the preview to each page that shapes the matched size and settles it there', async () => {
        const session = sessionFixture.getSession();
        const {page} = session;
        await session.command('windowResize', [1280, 900]);
        const sourceDirectory = mkdtempSync(join(tmpdir(), 'evb-e2e-size-outlier-'));
        onTestFinished(() => rm(sourceDirectory, {recursive: true, force: true}));
        const sourcePath = join(sourceDirectory, 'size-outlier-scan.pdf');
        await createSizeOutlierScanPdf(sourcePath);

        const observed: TScanCleanupDetectionJobState[] = [];
        const recorderName = `__recordSizeOutlierDetection${String(Date.now())}`;
        await page.exposeFunction(recorderName, (state: TScanCleanupDetectionJobState) => observed.push(state));
        await page.evaluate((name: string) => {
            const record: unknown = Reflect.get(window, name);
            if (typeof record !== 'function') {
                throw new Error(`Detection recorder ${name} is not exposed`);
            }
            window.electronAPI?.scanCleanup?.onDetectionJobState((state) => {
                void record(state);
            });
        }, recorderName);
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForPdfLoaded(page, 90_000);
        await waitForViewerInteractive(page, 90_000);
        for (const toast of await page.$$('button[aria-label="Dismiss"]')) {
            if (await toast.isVisible()) {
                await clickAsUser(page, toast);
            }
        }
        await clickAsUser(page, 'button[aria-label="Scan cleanup"]');
        await page.waitForSelector('.scan-cleanup-surface', {visible: true, timeout: 20_000});
        await waitForFunctionInPage(page, scanCleanupIsReady, {timeout: 120_000});

        // Detection is right about every layout, and names what shapes the size.
        const completed = observed.findLast((state) => state.status === 'completed');
        expect(completed?.results.map((result) => result.classification)).toEqual([
            ...Array.from({length: SPREAD_SHEETS}, () => 'two-page-spread'),
            'single-uncut-page',
        ]);
        expect(completed?.reviewEvidence ?? []).toEqual([]);
        expect(completed?.matchedSizeReview?.entries).toEqual([
            expect.objectContaining({pageNumber: WIDE_LEAF_PAGE, half: 'left', axes: 'width', role: 'sets-size'}),
            expect.objectContaining({pageNumber: CROSSING_PAGE, half: 'whole', axes: 'width', role: 'fitted-to-canvas'}),
        ]);

        // From Page 1, one line names the page that sets the width.
        await waitForFunctionInPage(
            page,
            (driver: number) =>
                document
                    .querySelector('[data-size-review-notice]')
                    ?.textContent?.includes(`Page ${String(driver)} sets the matched width.`) === true,
            {timeout: 60_000},
            WIDE_LEAF_PAGE,
        );
        expect(await page.$eval('[data-size-review-action]', (button) => button.textContent?.trim())).toBe('Review 2 pages');
        expect(await page.$eval('[data-needs-review-toggle]', (toggle) => toggle.getAttribute('aria-label'))).toBe('Needs review · 2');
        await waitForFunctionInPage(page, readMatchedCanvasWidth, {timeout: 60_000});
        const widenedCanvasWidth = (await page.evaluate(readMatchedCanvasWidth))!;
        expect(widenedCanvasWidth).toBeCloseTo(completed!.matchedSizeReview!.targetWidthPoints, 0);

        await clickAsUser(page, '[data-size-review-action]');
        await waitForFunctionInPage(
            page,
            (driver: number) => document.activeElement?.getAttribute('data-page-findings') === String(driver),
            {timeout: 20_000},
            WIDE_LEAF_PAGE,
        );
        expect(await page.$eval('[data-needs-review-toggle]', (toggle) => toggle.getAttribute('aria-pressed'))).toBe('true');
        // The filtered rail keeps source order.
        expect(
            await page.$$eval('.scan-thumbnail-list .scan-thumbnail-overlay', (overlays) =>
                overlays.map((overlay) => Number((overlay as HTMLElement).dataset.pageNumber)),
            ),
        ).toEqual([WIDE_LEAF_PAGE, CROSSING_PAGE]);
        expect(await page.evaluate(readFindingState)).toEqual({
            findings: String(WIDE_LEAF_PAGE),
            finding: 'matched-size',
            text: "This page's crop sets the matched width.",
            actions: [
                ['check-crop', 'Check crop'],
                ['keep-size', 'Keep this size'],
            ],
        });

        // Check crop lands on the left leaf's content box; its west edge is
        // brought in to where the other leaves' text starts.
        await clickAsUser(page, '[data-page-finding-action="check-crop"]');
        await waitForFunctionInPage(page, () => document.activeElement?.matches('.content-overlay[aria-label*="left half"]') === true, {
            timeout: 30_000,
        });
        for (let handle = 0; handle < 7; handle += 1) {
            await page.keyboard.press('Tab');
        }
        const westHandle = '.content-overlay[aria-label*="left half"] .content-handle.is-w';
        expect(await page.$eval(westHandle, (handle) => handle === document.activeElement)).toBe(true);
        // Each step redraws the page and its editable frame, so the handle is
        // focused again for the next one.
        for (let nudge = 0; nudge < 4; nudge += 1) {
            if (nudge > 0) {
                await page.waitForSelector(westHandle, {timeout: 30_000});
                await page.focus(westHandle);
            }
            await page.keyboard.down('Shift');
            await page.keyboard.press('ArrowRight');
            await page.keyboard.up('Shift');
            await waitForFunctionInPage(page, () => !/Updating preview|Preview updating/i.test(document.body.innerText), {timeout: 60_000});
        }

        // The matched size no longer depends on that leaf: Page 1 is drawn
        // narrower, and only the fitted landscape page is left to review.
        await waitForFunctionInPage(
            page,
            (fitted: number) =>
                document
                    .querySelector('[data-size-review-notice]')
                    ?.textContent?.includes(`Page ${String(fitted)} was scaled down to fit the matched width.`) === true,
            {timeout: 120_000},
            CROSSING_PAGE,
        );
        // Back to Page 1 with the preview's own page keys.
        await page.focus('.preview-pane');
        for (let pageNumber = WIDE_LEAF_PAGE - 1; pageNumber >= 1; pageNumber -= 1) {
            await page.keyboard.press('ArrowLeft');
            await waitForFunctionInPage(
                page,
                (expected: number) => document.querySelector('.page-label')?.textContent?.includes(`Page ${String(expected)} of`) === true,
                {timeout: 30_000},
                pageNumber,
            );
        }
        await waitForFunctionInPage(
            page,
            (before: number) => {
                const width = Number(
                    document
                        .querySelector('.uniform-canvas[data-matched-canvas-width-points]')
                        ?.getAttribute('data-matched-canvas-width-points'),
                );
                return (
                    document.querySelector('.page-label')?.textContent?.includes('Page 1 of') === true && width > 0 && width < before / 1.15
                );
            },
            {timeout: 120_000},
            widenedCanvasWidth,
        );

        await clickAsUser(page, '[data-size-review-action]');
        await waitForFunctionInPage(
            page,
            (fitted: number) => document.activeElement?.getAttribute('data-page-findings') === String(fitted),
            {timeout: 20_000},
            CROSSING_PAGE,
        );
        expect(await page.evaluate(readFindingState)).toEqual({
            findings: String(CROSSING_PAGE),
            finding: 'layout-size',
            text: 'Detected as a single page. This page was scaled down to fit the matched width.',
            actions: [
                ['spread', 'Two-page spread'],
                ['single', 'Keep as single'],
            ],
        });
        // Keeping it single answers the layout; the fitted size stays a calm, separate question.
        await clickAsUser(page, '[data-page-finding-action="single"]');
        await waitForFunctionInPage(
            page,
            () => document.querySelector('[data-page-finding]')?.getAttribute('data-page-finding') === 'matched-size',
            {timeout: 120_000},
        );
        expect(await page.evaluate(() => document.activeElement === document.body)).toBe(false);
        expect((await page.evaluate(readFindingState)).text).toBe('This page was scaled down to fit the matched width.');
        await clickAsUser(page, '[data-page-finding-action="keep-size"]');
        await waitForFunctionInPage(
            page,
            () =>
                document.querySelector('[data-page-findings]') === null &&
                document.querySelector('[data-size-review-notice]') === null &&
                document.querySelector('[data-needs-review-toggle]') === null,
            {timeout: 30_000},
        );
        await waitForFunctionInPage(page, scanCleanupIsReady, {timeout: 120_000});

        // Every page of the cleaned document shares the leaf-sized page.
        await clickAsUser(page, '.scan-cleanup-toolbar-primary-action');
        await waitForFunctionInPage(
            page,
            (source: string) => {
                const active = (window as IWorkspaceExposeProbeWindow).__evbTestApi?.readActiveWorkspaceStateValues?.(['originalPath']);
                return (
                    typeof active?.originalPath === 'string' &&
                    active.originalPath !== source &&
                    active.originalPath.endsWith('— cleaned.pdf')
                );
            },
            {timeout: 180_000},
            sourcePath,
        );
        const {originalPath: outputPath} = await readWorkspaceStateValues(page, ['originalPath']);
        const output = await PDFDocument.load(readFileSync(outputPath as string));
        const sizes = output.getPages().map((outputPage) => outputPage.getSize());
        expect(sizes).toHaveLength(SPREAD_SHEETS * 2 + 1);
        const [first] = sizes;
        for (const size of sizes) {
            expect(size.width).toBeCloseTo(first!.width, 1);
            expect(size.height).toBeCloseTo(first!.height, 1);
        }
        const widened = completed!.matchedSizeReview!.targetWidthPoints;
        expect(first!.width, JSON.stringify({sizes, widened})).toBeLessThan(widened / 1.15);
        expect(first!.width).toBeLessThan(first!.height);
    });
});
