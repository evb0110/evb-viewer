import {
    createScanCleanupFacingFixture,
    facingInk,
    FACING_FIXTURE_INDEX,
    FACING_FIXTURE_PLATE,
    readScanCleanupFacingPreview,
} from '@tests/helpers/createScanCleanupFacingFixture';
import {execFileSync} from 'node:child_process';
import {mkdtempSync, readFileSync, writeFileSync} from 'node:fs';
import {rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {decode, encode} from 'fast-png';
import {PDFDocument} from 'pdf-lib';
import {describe, expect, it, onTestFinished} from 'vitest';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {clickAsUser, clickFoundAsUser} from '@tests/e2e/electron/helpers/userInput';
import {waitForFunctionInPage} from '@tests/e2e/electron/helpers/pageRuntime';
import {openPdfInApp, waitForPdfLoaded, waitForViewerInteractive} from '@tests/e2e/electron/helpers/viewerCore';
import {type IWorkspaceExposeProbeWindow, readWorkspaceStateValues} from '@tests/e2e/electron/helpers/workspaceExpose';

const FIXTURE_DPI = 150;
const FIXTURE_WIDTH_PX = 825;
const FIXTURE_HEIGHT_PX = 1_275;
const PX_PER_MM = FIXTURE_DPI / 25.4;
/**
 * Where each leaf's text block starts, in pixels at 150 DPI. Leaves 1 and 2
 * are a title opening whose ink starts 1 mm apart, 3 to 4 mm under the
 * running heads' tail (leaf 8); leaves 3 to 7 are a shoulder and the running
 * heads. A cluster grown from the lowest ink top ends between the two title
 * leaves and printed them 4 mm apart.
 */
const LEAF_INK_TOPS_PX = [146, 152, 100, 118, 118, 118, 118, 126];

const sessionFixture = createElectronE2ESessionFixture({sessionName: () => `e2e-scan-cleanup-ink-placement-${Date.now()}`});

/**
 * A scanned page: one leaf, or a spread of two leaves with a fold shadow
 * between them. Each leaf carries a text block whose ink starts at the given
 * top, in pixels at 150 DPI; a spread's right block is `rightColumns` wide.
 */
async function createScannedBookPdf(path: string, pages: ReadonlyArray<readonly number[]>, rightColumns = 26) {
    const doc = await PDFDocument.create();
    for (const leafTops of pages) {
        const widthPx = FIXTURE_WIDTH_PX * leafTops.length;
        const pixels = new Uint8Array(widthPx * FIXTURE_HEIGHT_PX).fill(245);
        for (const [leaf, top] of leafTops.entries()) {
            for (let line = 0; line < 12; line += 1) {
                for (let column = 0; column < (leaf === 1 ? rightColumns : 26); column += 1) {
                    const left = leaf * FIXTURE_WIDTH_PX + 150 + column * 20;
                    const glyphTop = top + line * 40;
                    for (let y = glyphTop; y < glyphTop + 15; y += 1) {
                        pixels.fill(40, y * widthPx + left, y * widthPx + left + 12);
                    }
                }
            }
        }
        if (leafTops.length === 2) {
            for (let y = 0; y < FIXTURE_HEIGHT_PX; y += 1) {
                for (let x = FIXTURE_WIDTH_PX - 12; x < FIXTURE_WIDTH_PX + 12; x += 1) {
                    pixels[y * widthPx + x] = 150 + Math.abs(x - FIXTURE_WIDTH_PX) * 4;
                }
            }
        }
        const image = await doc.embedPng(
            encode({
                width: widthPx,
                height: FIXTURE_HEIGHT_PX,
                channels: 1,
                data: pixels,
            }),
        );
        const width = (widthPx / FIXTURE_DPI) * 72;
        const height = (FIXTURE_HEIGHT_PX / FIXTURE_DPI) * 72;
        doc.addPage([width, height]).drawImage(image, {
            x: 0,
            y: 0,
            width,
            height,
        });
    }
    writeFileSync(path, await doc.save());
}

/** The first painted row of an output page, in millimetres from its top. */
function readInkTopMm(pdfPath: string, pageNumber: number, outputPrefix: string) {
    execFileSync(resolveExternalPdfOracle('pdftoppm'), [
        '-f',
        String(pageNumber),
        '-l',
        String(pageNumber),
        '-singlefile',
        '-gray',
        '-png',
        '-r',
        String(FIXTURE_DPI),
        pdfPath,
        outputPrefix,
    ]);
    const image = decode(readFileSync(`${outputPrefix}.png`));
    for (let y = 0; y < image.height; y += 1) {
        for (let x = 0; x < image.width; x += 1) {
            if ((image.data[(y * image.width + x) * image.channels] ?? 255) < 128) {
                return y / PX_PER_MM;
            }
        }
    }
    throw new Error(`Output page ${String(pageNumber)} has no ink`);
}

/** Opens a generated book in Scan cleanup and, unless told not to, waits until it can run. */
async function openInScanCleanup(pages: ReadonlyArray<readonly number[]> | 'facing', rightColumns?: number, waitForDetection = true) {
    const session = sessionFixture.getSession();
    await session.command('windowResize', [1280, 900]);
    const sourceDirectory = mkdtempSync(join(tmpdir(), 'evb-e2e-cleanup-ink-placement-'));
    onTestFinished(() => rm(sourceDirectory, {recursive: true, force: true}));
    const sourcePath = join(sourceDirectory, 'scanned-book.pdf');
    if (pages === 'facing') {
        writeFileSync(sourcePath, await createScanCleanupFacingFixture());
    } else {
        await createScannedBookPdf(sourcePath, pages, rightColumns);
    }
    await openPdfInApp(session.page, sourcePath, 90_000);
    await waitForPdfLoaded(session.page, 90_000);
    await waitForViewerInteractive(session.page, 90_000);

    for (const toast of await session.page.$$('button[aria-label="Dismiss"]')) {
        if (await toast.isVisible()) {
            await clickAsUser(session.page, toast);
        }
    }
    await clickAsUser(session.page, 'button[aria-label="Scan cleanup"]');
    await session.page.waitForSelector('.scan-cleanup-surface', {
        visible: true,
        timeout: 20_000,
    });
    if (waitForDetection) {
        await waitForFunctionInPage(
            session.page,
            () => {
                const action = document.querySelector<HTMLButtonElement>('.scan-cleanup-toolbar-primary-action');
                if (!action || action.disabled || action.getAttribute('aria-disabled') === 'true') {
                    return false;
                }
                const rect = action.getBoundingClientRect();
                const hit = document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
                return (
                    (hit === action || action.contains(hit)) &&
                    document.querySelector('.scan-cleanup-surface')?.getAttribute('data-detection-status') === 'completed' &&
                    !/Building cleanup preview|Preview updating|Updating preview|Reading page images/i.test(document.body.innerText)
                );
            },
            {timeout: 120_000},
        );
    }
    return {
        session,
        sourceDirectory,
        sourcePath,
    };
}

async function runCleanup({session, sourcePath}: Awaited<ReturnType<typeof openInScanCleanup>>) {
    await clickAsUser(session.page, '.scan-cleanup-toolbar-primary-action');
    await waitForFunctionInPage(
        session.page,
        (source: string) => {
            const active = (window as IWorkspaceExposeProbeWindow).__evbTestApi?.readActiveWorkspaceStateValues?.(['originalPath']);
            return (
                typeof active?.originalPath === 'string' && active.originalPath !== source && active.originalPath.endsWith('— cleaned.pdf')
            );
        },
        {timeout: 180_000},
        sourcePath,
    );
    const {originalPath: outputPath} = await readWorkspaceStateValues(session.page, ['originalPath']);
    expect(typeof outputPath).toBe('string');
    return outputPath as string;
}

async function selectFacingPage(session: ReturnType<typeof sessionFixture.getSession>, sourcePage: number) {
    await clickAsUser(
        session.page,
        `.scan-thumbnail-list [data-document-thumbnail-item]:has(.scan-thumbnail-overlay[data-page-number="${sourcePage}"])`,
    );
    await waitForFunctionInPage(
        session.page,
        (number: number) => {
            const ready = [
                ...document.querySelectorAll<HTMLImageElement>('.cleaned-outputs img.preview-pixel:not(.is-incoming):not(.is-outgoing)'),
            ];
            return (
                ready.length === 2 &&
                ready.every(
                    (image) => image.complete && image.naturalWidth > 0 && image.alt.startsWith(`Cleaned scan preview for page ${number},`),
                ) &&
                !document.querySelector('.refresh-indicator, .preview-loading')
            );
        },
        {timeout: 60_000},
        sourcePage,
    );
}

function renderSavedInk(pdf: string, pageNumber: number, prefix: string, dpi: number) {
    execFileSync(resolveExternalPdfOracle('pdftoppm'), [
        '-f',
        String(pageNumber),
        '-l',
        String(pageNumber),
        '-singlefile',
        '-gray',
        '-png',
        '-r',
        String(dpi),
        pdf,
        prefix,
    ]);
    return facingInk(readFileSync(`${prefix}.png`), dpi);
}

describe('scan cleanup ink placement', () => {
    it('prints two title leaves whose ink agrees at one height', async () => {
        const opened = await openInScanCleanup(LEAF_INK_TOPS_PX.map((top) => [top]));
        const outputPath = await runCleanup(opened);

        const versoTopMm = readInkTopMm(outputPath, 1, join(opened.sourceDirectory, 'verso'));
        const rectoTopMm = readInkTopMm(outputPath, 2, join(opened.sourceDirectory, 'recto'));
        const scannedApartMm = (LEAF_INK_TOPS_PX[1]! - LEAF_INK_TOPS_PX[0]!) / PX_PER_MM;
        expect(Math.abs(rectoTopMm - versoTopMm)).toBeLessThanOrEqual(scannedApartMm);

        // Resulting matched page size matches the largest cropped content plus margins,
        // not the uncropped 396 x 612 pt source sheet.
        const cleanedDoc = await PDFDocument.load(readFileSync(outputPath));
        const outputSizes = cleanedDoc.getPages().map((pdfPage) => pdfPage.getSize());
        expect(outputSizes.length).toBe(LEAF_INK_TOPS_PX.length);
        const firstSize = outputSizes[0]!;
        const sourceWidthPt = (FIXTURE_WIDTH_PX / FIXTURE_DPI) * 72;
        const sourceHeightPt = (FIXTURE_HEIGHT_PX / FIXTURE_DPI) * 72;
        expect(firstSize.width).toBeLessThan(sourceWidthPt - 60);
        expect(firstSize.height).toBeLessThan(sourceHeightPt - 200);
        for (const size of outputSizes) {
            expect(Math.abs(size.width - firstSize.width)).toBeLessThanOrEqual(1);
            expect(Math.abs(size.height - firstSize.height)).toBeLessThanOrEqual(1);
        }
    }, 300_000);

    it("previews a spread's halves where the cleaned PDF prints them", async () => {
        // The recto's ink starts within 4 mm of the running heads, the verso's,
        // 1 mm lower, does not; it sits with three lower leaves instead. The
        // sheet takes the running heads' correction for both halves. A preview
        // that resolved the verso on its own placed it 7 mm lower than the run.
        const opened = await openInScanCleanup([
            [126, 120],
            ...Array.from({length: 30}, () => [100]),
            ...Array.from({length: 3}, () => [141]),
        ]);
        await waitForFunctionInPage(opened.session.page, () => document.querySelectorAll('[data-output-half] .placed-image').length === 2, {
            timeout: 60_000,
        });
        const previewTopsMm = await opened.session.page.evaluate(() =>
            Object.fromEntries(
                [...document.querySelectorAll<HTMLElement>('[data-output-half]')].map((area) => {
                    const canvas = area.querySelector<HTMLElement>('.uniform-canvas')!;
                    const canvasRect = canvas.getBoundingClientRect();
                    const placedRect = area.querySelector('.placed-image')!.getBoundingClientRect();
                    const canvasHeightMm = (Number(canvas.dataset.matchedCanvasHeightPoints) / 72) * 25.4;
                    return [area.dataset.outputHalf, ((placedRect.top - canvasRect.top) / canvasRect.height) * canvasHeightMm];
                }),
            ),
        );
        const outputPath = await runCleanup(opened);
        const printedTopsMm = {
            left: readInkTopMm(outputPath, 1, join(opened.sourceDirectory, 'verso')),
            right: readInkTopMm(outputPath, 2, join(opened.sourceDirectory, 'recto')),
        };
        expect(previewTopsMm.left).toBeCloseTo(printedTopsMm.left, 0);
        expect(previewTopsMm.right).toBeCloseTo(printedTopsMm.right, 0);
    }, 300_000);
    it('places the facing index in the preview and saved raster while removing the rail and preserving the plate border', async () => {
        const opened = await openInScanCleanup('facing', undefined, false);
        const {page} = opened.session;
        await clickAsUser(page, '[data-document-output]');
        await clickFoundAsUser(
            page,
            () =>
                [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(
                    (option) => option.textContent?.trim() === 'Black and white',
                ),
            undefined,
            {description: 'Black and white'},
        );
        await waitForFunctionInPage(
            page,
            () => document.querySelector('.scan-cleanup-surface')?.getAttribute('data-detection-status') === 'completed',
            {timeout: 90_000},
        );
        await selectFacingPage(opened.session, FACING_FIXTURE_INDEX);
        const previews = (await page.evaluate(readScanCleanupFacingPreview)).map(({half, png, dpi}) => ({
            half,
            dpi,
            ink: facingInk(Buffer.from(png, 'base64'), dpi),
        }));
        expect(previews.map(({half}) => half)).toEqual(['left', 'right']);
        for (const landmark of ['bodyX', 'headX', 'headY'] as const) {
            expect(previews[0]!.ink[landmark]).not.toBeNull();
            expect(previews[1]!.ink[landmark]).not.toBeNull();
            expect(Math.abs(previews[0]!.ink[landmark]! - previews[1]!.ink[landmark]!)).toBeLessThan((2 * 72) / 25.4);
        }
        const output = await runCleanup(opened);
        for (const [index, preview] of previews.entries()) {
            const saved = renderSavedInk(
                output,
                FACING_FIXTURE_INDEX * 2 - 1 + index,
                join(opened.sourceDirectory, preview.half!),
                preview.dpi,
            );
            expect(saved.tallestColumnShare).toBeLessThan(0.42);
            for (const landmark of ['bodyX', 'headX', 'headY'] as const) {
                expect(saved[landmark]).not.toBeNull();
                expect(Math.abs(saved[landmark]! - preview.ink[landmark]!)).toBeLessThanOrEqual(72 / preview.dpi + 0.01);
            }
        }
        const plate = renderSavedInk(output, FACING_FIXTURE_PLATE * 2, join(opened.sourceDirectory, 'plate'), FIXTURE_DPI);
        expect(plate.tallestColumnShare).toBeGreaterThan(0.5);
        expect(plate.bodyX).not.toBeNull();
    });

    it('keeps the Original images plate and clips source text outside its placed crop', async () => {
        const opened = await openInScanCleanup('facing', undefined, false);
        const {page} = opened.session;
        await clickAsUser(page, '[data-document-output]');
        await clickFoundAsUser(
            page,
            () =>
                [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(
                    (option) => option.textContent?.trim() === 'Original images',
                ),
            undefined,
            {description: 'Original images'},
        );
        await waitForFunctionInPage(
            page,
            () => document.querySelector('.scan-cleanup-surface')?.getAttribute('data-detection-status') === 'completed',
            {timeout: 90_000},
        );
        const output = await runCleanup(opened);
        const ordinal = String(FACING_FIXTURE_PLATE * 2);
        const text = execFileSync(resolveExternalPdfOracle('pdftotext'), ['-bbox', '-f', ordinal, '-l', ordinal, output, '-'], {
            encoding: 'utf8',
        });
        const caption = /<word xMin="([\d.]+)" yMin="([\d.]+)"[^>]+>Vat\.<\/word>/u.exec(text);
        expect(caption).not.toBeNull();
        // Caption follows the plate within the matched page's physical margins.
        const pageSize = (await PDFDocument.load(readFileSync(output))).getPage(Number(ordinal) - 1).getSize();
        expect(Number(caption?.[1])).toBeGreaterThanOrEqual((5 * 72) / 25.4 - 1);
        expect(Number(caption?.[2])).toBeLessThan(pageSize.height - (5 * 72) / 25.4);
        expect(text).not.toContain('Outside');
        expect(
            renderSavedInk(output, Number(ordinal), join(opened.sourceDirectory, 'original-plate'), FIXTURE_DPI).tallestColumnShare,
        ).toBeGreaterThan(0.5);
    });
});
