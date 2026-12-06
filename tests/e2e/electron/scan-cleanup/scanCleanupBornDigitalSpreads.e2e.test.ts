import {execFileSync} from 'node:child_process';
import {mkdtempSync, readFileSync, writeFileSync} from 'node:fs';
import {rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {decode, encode} from 'fast-png';
import {PDFDict, PDFDocument, type PDFFont, PDFName, PDFNumber, type PDFPage, rgb, StandardFonts} from 'pdf-lib';
import {describe, expect, it, onTestFinished} from 'vitest';
import type {TScanCleanupDetectionJobState} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {readPdfPageSnapshots} from '@tests/e2e/electron/helpers/fixtures';
import {clickAsUser, clickFoundAsUser} from '@tests/e2e/electron/helpers/userInput';
import {waitForFunctionInPage} from '@tests/e2e/electron/helpers/pageRuntime';
import {openPdfInApp, waitForPdfLoaded, waitForViewerInteractive} from '@tests/e2e/electron/helpers/viewerCore';
import {type IWorkspaceExposeProbeWindow, readWorkspaceStateValues} from '@tests/e2e/electron/helpers/workspaceExpose';

const sessionFixture = createElectronE2ESessionFixture({sessionName: () => `e2e-scan-cleanup-born-digital-spreads-${Date.now()}`});

const PAGE_WIDTH = 464.882;
const PAGE_HEIGHT = 680.315;
const WORDS = 'the commission prepared a critical edition of the slavonic bible from every surviving manuscript tradition'.split(' ');

/** A justified page body: a marker line, then full-width lines of words. */
function drawPageBody(page: PDFPage, font: PDFFont, left: number, marker: string) {
    page.drawText(marker, {
        x: left,
        y: 600,
        size: 11,
        font,
    });
    for (let line = 0; line < 34; line += 1) {
        const words = WORDS.slice(line % 5)
            .concat(WORDS)
            .slice(0, 9)
            .join(' ');
        page.drawText(words, {
            x: left,
            y: 575 - line * 14,
            size: 10,
            font,
        });
    }
}

/**
 * An InDesign-style spread export: a lone first page at page size, then pages
 * two pages wide with a blank paper gutter, one of them with a blank verso.
 * A non-standard font without glyph widths can render with a fallback font,
 * but the split cannot measure its text.
 */
async function createBornDigitalSpreadsPdf(
    path: string,
    {
        fontWidths,
        closingPage,
    }: {
        fontWidths: boolean;
        closingPage: boolean;
    },
) {
    const doc = await PDFDocument.create();
    const font = await doc.embedFont(StandardFonts.TimesRoman);
    drawPageBody(doc.addPage([PAGE_WIDTH, PAGE_HEIGHT]), font, 70, 'TITLE PAGE');
    const spread = doc.addPage([PAGE_WIDTH * 2, PAGE_HEIGHT]);
    drawPageBody(spread, font, 70, 'VERSO TWO');
    drawPageBody(spread, font, PAGE_WIDTH + 55, 'RECTO TWO');
    drawPageBody(doc.addPage([PAGE_WIDTH * 2, PAGE_HEIGHT]), font, PAGE_WIDTH + 55, 'RECTO THREE');
    if (closingPage) {
        // Two more spreads and a lone last page, as an export of a whole book
        // ends: its first and last pages are the only single ones.
        for (const marker of ['RECTO FOUR', 'RECTO FIVE']) {
            drawPageBody(doc.addPage([PAGE_WIDTH * 2, PAGE_HEIGHT]), font, PAGE_WIDTH + 55, marker);
        }
        drawPageBody(doc.addPage([PAGE_WIDTH, PAGE_HEIGHT]), font, 70, 'CLOSING PAGE');
    }
    await font.embed();
    const fontDictionary = doc.context.lookup(font.ref, PDFDict);
    if (fontWidths) {
        const codes = Array.from({length: 95}, (_, index) => 32 + index);
        fontDictionary.set(PDFName.of('FirstChar'), PDFNumber.of(32));
        fontDictionary.set(PDFName.of('LastChar'), PDFNumber.of(126));
        fontDictionary.set(
            PDFName.of('Widths'),
            doc.context.obj(codes.map((code) => Math.round(font.widthOfTextAtSize(String.fromCharCode(code), 1000)))),
        );
    } else {
        fontDictionary.set(PDFName.of('BaseFont'), PDFName.of('CustomUnmeasured'));
    }
    writeFileSync(path, await doc.save());
}

const RULE_WIDTH = 6;
const RULE_HEIGHT = 480;
/** How far each leaf's rule stands from the fold, in points. */
const RULE_GUTTER_DISTANCE = 20;

/**
 * One spread whose leaves each carry a coloured rule beside the fold: blue on
 * the verso, red on the recto. A page box wider than the leaf's crop reaches
 * the facing leaf's rule.
 */
async function createRuledSpreadPdf(path: string) {
    const doc = await PDFDocument.create();
    const font = await doc.embedFont(StandardFonts.TimesRoman);
    const spread = doc.addPage([PAGE_WIDTH * 2, PAGE_HEIGHT]);
    drawPageBody(spread, font, 110, 'VERSO TWO');
    drawPageBody(spread, font, PAGE_WIDTH + 55, 'RECTO TWO');
    for (const rule of [
        {
            x: PAGE_WIDTH - RULE_GUTTER_DISTANCE - RULE_WIDTH,
            color: rgb(0, 0, 1),
        },
        {
            x: PAGE_WIDTH + RULE_GUTTER_DISTANCE,
            color: rgb(1, 0, 0),
        },
    ]) {
        spread.drawRectangle({
            x: rule.x,
            y: 110,
            width: RULE_WIDTH,
            height: RULE_HEIGHT,
            color: rule.color,
        });
    }
    writeFileSync(path, await doc.save());
}

/**
 * A 150 DPI scanned two-page text spread whose fold carries a warm tint.
 * Whole-spread color analysis counts that gutter strip as page color; per-leaf
 * analysis sees two monochrome text leaves.
 */
async function createTintedGutterSpreadPdf(path: string) {
    const width = 1600;
    const height = 1100;
    const data = new Uint8Array(width * height * 3);
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            let r = 238;
            let g = 238;
            let b = 238;
            if (x >= 780 && x < 820) {
                const distance = Math.abs(x + 0.5 - 800) / 20;
                const base = Math.floor(226 - 130 * Math.max(0, 1 - distance));
                r = Math.min(255, base + 40);
                g = base;
                b = base;
            } else if (((x >= 90 && x < 720) || (x >= 880 && x < 1510)) && y >= 120 && y < 980) {
                const column = x < 800 ? x - 90 : x - 880;
                const row = (y - 120) % 36 < 12;
                const word = (Math.floor(column / 9) + Math.floor((y - 120) / 36)) % 11 < 8 && column % 9 < 6;
                if (row && word) {
                    r = 26;
                    g = 26;
                    b = 26;
                }
            }
            const offset = (y * width + x) * 3;
            data[offset] = r;
            data[offset + 1] = g;
            data[offset + 2] = b;
        }
    }
    const pngBytes = encode({
        width,
        height,
        data,
        channels: 3,
        depth: 8,
    });
    const doc = await PDFDocument.create();
    const embedded = await doc.embedPng(pngBytes);
    const pageWidthPt = (width / 150) * 72;
    const pageHeightPt = (height / 150) * 72;
    const page = doc.addPage([pageWidthPt, pageHeightPt]);
    page.drawImage(embedded, {
        x: 0,
        y: 0,
        width: pageWidthPt,
        height: pageHeightPt,
    });
    writeFileSync(path, await doc.save());
}

/** Lists image entries from `pdfimages -list` as `{page, color, bpc}`. */
function listPdfImages(pdfPath: string) {
    const pdfimages = resolveExternalPdfOracle('pdfimages');
    const stdout = execFileSync(pdfimages, ['-list', pdfPath], {encoding: 'utf8'});
    return stdout
        .split('\n')
        .slice(2)
        .map((line) => line.trim())
        .filter((line) => line.length > 0)
        .map((line) => {
            const columns = line.split(/\s+/);
            return {
                page: Number(columns[0]),
                type: columns[2] ?? '',
                color: columns[5] ?? '',
                bpc: Number(columns[7]),
            };
        })
        .filter((entry) => entry.type === 'image');
}

/**
 * What a page paints between two fractions of its width, at one pixel per
 * point: each rule's colour and the text.
 */
function readPagePaint(pdfPath: string, pageNumber: number, [fromX, toX]: readonly [number, number] = [0, 1]) {
    const outputDirectory = mkdtempSync(join(tmpdir(), 'evb-e2e-spread-paint-'));
    onTestFinished(() =>
        rm(outputDirectory, {
            recursive: true,
            force: true,
        }),
    );
    const outputPrefix = join(outputDirectory, 'page');
    execFileSync(resolveExternalPdfOracle('pdftoppm'), [
        '-f',
        String(pageNumber),
        '-l',
        String(pageNumber),
        '-singlefile',
        '-png',
        '-r',
        '72',
        pdfPath,
        outputPrefix,
    ]);
    const image = decode(readFileSync(`${outputPrefix}.png`));
    const paint = {
        blue: 0,
        red: 0,
        text: 0,
    };
    for (let y = 0; y < image.height; y += 1) {
        for (let x = Math.round(image.width * fromX); x < Math.round(image.width * toX); x += 1) {
            const offset = (y * image.width + x) * image.channels;
            const [red = 255, green = 255, blue = 255] = [image.data[offset], image.data[offset + 1], image.data[offset + 2]];
            // Any tint counts, so an antialiased sliver of a rule is seen too.
            if (blue > red + 50 && blue > green + 50) {
                paint.blue += 1;
            } else if (red > green + 50 && red > blue + 50) {
                paint.red += 1;
            } else if (red < 100 && green < 100 && blue < 100) {
                paint.text += 1;
            }
        }
    }
    return paint;
}

/** Opens a fresh spread export in Scan cleanup and waits for detection. */
function openSpreadExportInScanCleanup(fontWidths: boolean, closingPage = false) {
    return openInScanCleanup((sourcePath) =>
        createBornDigitalSpreadsPdf(sourcePath, {
            fontWidths,
            closingPage,
        }),
    );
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

/** Writes a PDF, opens it in Scan cleanup and waits for detection. */
async function openInScanCleanup(writeSource: (sourcePath: string) => Promise<void>) {
    const session = sessionFixture.getSession();
    await session.command('windowResize', [1280, 900]);
    const sourceDirectory = mkdtempSync(join(tmpdir(), 'evb-e2e-born-digital-spreads-'));
    onTestFinished(() =>
        rm(sourceDirectory, {
            recursive: true,
            force: true,
        }),
    );
    const sourcePath = join(sourceDirectory, 'spread-export.pdf');
    await writeSource(sourcePath);
    const observed: TScanCleanupDetectionJobState[] = [];
    // Each test registers its own recorder: a page keeps exposed functions.
    const recorderName = `__recordBornDigitalSpreadDetection${String(Date.now())}`;
    await session.page.exposeFunction(recorderName, (state: TScanCleanupDetectionJobState) => observed.push(state));
    await session.page.evaluate((name: string) => {
        const record: unknown = Reflect.get(window, name);
        if (typeof record !== 'function') {
            throw new Error(`Detection recorder ${name} is not exposed`);
        }
        window.electronAPI?.scanCleanup?.onDetectionJobState((state) => {
            void record(state);
        });
    }, recorderName);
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
    await waitForFunctionInPage(session.page, scanCleanupIsReady, {timeout: 120_000});
    return {
        session,
        sourcePath,
        observed,
    };
}

/** Picks an option of a settings select by its visible label, as a person does. */
async function chooseOption(session: ReturnType<typeof sessionFixture.getSession>, select: string, label: string) {
    await clickAsUser(session.page, select);
    await clickFoundAsUser(
        session.page,
        (text: string) =>
            [...document.querySelectorAll('[role="option"]')].find(
                (option) => option.checkVisibility() && option.textContent?.trim() === text,
            ),
        label,
        {description: label},
    );
    await waitForFunctionInPage(
        session.page,
        (selector: string, text: string) => {
            const control = document.querySelector(selector);
            return control?.textContent?.trim() === text && control.getAttribute('aria-expanded') === 'false';
        },
        {timeout: 20_000},
        select,
        label,
    );
}

/** Runs Clean up and returns the saved file's path. */
async function saveCleanedPdf(session: ReturnType<typeof sessionFixture.getSession>, sourcePath: string) {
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

/** Runs Clean up and returns the output's leading text per page. */
async function cleanUp(session: ReturnType<typeof sessionFixture.getSession>, sourcePath: string) {
    return (await readPdfPageSnapshots(await saveCleanedPdf(session, sourcePath))).map(
        (page) => page.textSnippet.match(/^(?:TITLE PAGE|VERSO TWO|RECTO TWO|RECTO THREE)/)?.[0] ?? page.textSnippet,
    );
}

function readPageLayoutLabels(session: ReturnType<typeof sessionFixture.getSession>) {
    return session.page.$$eval('.scan-thumbnail-list [data-document-thumbnail-item]', (items) =>
        items.map((item) => (item as HTMLElement).innerText.replace(/\s+/g, ' ').trim().split(' · ')[0]),
    );
}

describe('scan cleanup of a born-digital spread export', () => {
    it("cuts every facing pair where its pages meet and keeps each page's text", async () => {
        const {session, sourcePath, observed} = await openSpreadExportInScanCleanup(true);
        expect(await readPageLayoutLabels(session)).toEqual(['1 Single', '2 Spread', '3 Spread']);
        const completed = observed.findLast((state) => state.status === 'completed');
        expect(completed?.results.map((result) => result.pagePlanEvidence?.automaticSplit?.xNormalized ?? null)).toEqual([null, 0.5, 0.5]);

        expect(await cleanUp(session, sourcePath)).toEqual(['TITLE PAGE', 'VERSO TWO', 'RECTO TWO', '', 'RECTO THREE']);
    }, 300_000);

    it('names the source pages whose text a split could not keep', async () => {
        const {session, sourcePath} = await openSpreadExportInScanCleanup(false);
        expect(await readPageLayoutLabels(session)).toEqual(['1 Single', '2 Spread', '3 Spread']);
        expect(await cleanUp(session, sourcePath)).toEqual(['TITLE PAGE', '', '', '', '']);
        await waitForFunctionInPage(session.page, () => document.body.innerText.includes('source pages became'), {timeout: 20_000});
        expect(await session.page.evaluate(() => document.body.innerText)).toContain(
            'Source text was omitted from outputs of 2 source page(s): 2, 3. Search and copy are unavailable on the affected output pages.',
        );
    }, 300_000);

    it("shapes a spread export's thumbnail cards like its spreads", async () => {
        const {session} = await openSpreadExportInScanCleanup(true, true);
        const card = await session.page.$eval(
            '.scan-thumbnail-list [data-document-thumbnail-item]:has(.scan-thumbnail-overlay[data-page-number="2"])',
            (item) => {
                const rect = item.getBoundingClientRect();
                return {
                    width: rect.width,
                    height: rect.height,
                    label: (item as HTMLElement).innerText.replace(/\s+/g, ' ').trim(),
                };
            },
        );
        expect(card.label).toContain('Spread');
        // A portrait card around a landscape spread leaves most of it empty.
        expect(card.height, JSON.stringify(card)).toBeLessThan(card.width);
    }, 300_000);

    it("keeps the facing leaf's paint out of a preserved leaf's margins", async () => {
        const {session, sourcePath} = await openInScanCleanup(createRuledSpreadPdf);
        const {page} = session;
        await clickAsUser(page, '[data-settings-tab="document"]');
        await chooseOption(session, '[aria-label="Page layout"]', 'Force two-page spreads');
        await chooseOption(session, '[data-document-output]', 'Original images');
        // Matched page size is on by default; with margins it gives each leaf a
        // page box wider than its crop, which is what reaches the facing leaf.
        const matchPageSize = await page.$$eval(
            'label',
            (labels, text) => labels.find((label) => label.textContent?.trim() === text)?.getAttribute('for'),
            'Match page size with other pages',
        );
        expect(await page.$eval(`[id="${String(matchPageSize)}"]`, (checkbox) => checkbox.getAttribute('aria-checked'))).toBe('true');
        await clickAsUser(page, 'input[data-margin-side="all"]', {count: 3});
        await page.type('input[data-margin-side="all"]', '20');
        await page.keyboard.press('Enter');
        await waitForFunctionInPage(page, () => document.querySelector<HTMLInputElement>('input[data-margin-side="all"]')?.value === '20', {
            timeout: 20_000,
        });
        await waitForFunctionInPage(page, scanCleanupIsReady, {timeout: 60_000});

        const outputPath = await saveCleanedPdf(session, sourcePath);
        const source = {
            verso: readPagePaint(sourcePath, 1, [0, 0.5]),
            recto: readPagePaint(sourcePath, 1, [0.5, 1]),
        };
        const output = {
            verso: readPagePaint(outputPath, 1),
            recto: readPagePaint(outputPath, 2),
        };
        const paint = JSON.stringify({
            source,
            output,
        });
        expect((await readPdfPageSnapshots(outputPath)).length).toBe(2);
        expect(source.verso.text, paint).toBeGreaterThan(0);
        expect(source.recto.text, paint).toBeGreaterThan(0);
        expect(source.verso.blue, paint).toBeGreaterThan(0);
        expect(source.recto.red, paint).toBeGreaterThan(0);
        // Each leaf keeps the rule and the text it had in the source, give or
        // take antialiasing and a rescale onto the matched page size.
        expect(output.verso.blue, paint).toBeGreaterThanOrEqual(source.verso.blue * 0.75);
        expect(output.recto.red, paint).toBeGreaterThanOrEqual(source.recto.red * 0.75);
        expect(output.verso.text, paint).toBeGreaterThanOrEqual(source.verso.text * 0.75);
        expect(output.recto.text, paint).toBeGreaterThanOrEqual(source.recto.text * 0.75);
        // The facing leaf's rule stands 40 pt from this leaf's own, inside the
        // 20 mm margin of its page box, and none of it shows.
        expect(
            {
                versoShowsRectoRule: output.verso.red,
                rectoShowsVersoRule: output.recto.blue,
            },
            paint,
        ).toEqual({
            versoShowsRectoRule: 0,
            rectoShowsVersoRule: 0,
        });
    });

    it('publishes both leaves as 1-bit B&W when only the spread gutter carries a warm tint', async () => {
        const {session, sourcePath} = await openInScanCleanup(createTintedGutterSpreadPdf);
        const {page} = session;
        await clickAsUser(page, '[data-settings-tab="document"]');
        await chooseOption(session, '[aria-label="Page layout"]', 'Detect automatically');
        await chooseOption(session, '[data-document-output]', 'Auto — recommended per page');
        await waitForFunctionInPage(page, scanCleanupIsReady, {timeout: 60_000});
        const outputPath = await saveCleanedPdf(session, sourcePath);
        const images = listPdfImages(outputPath);
        expect(images.length).toBeGreaterThanOrEqual(2);
        expect(images.map((entry) => entry.page)).toEqual([1, 2]);
        expect(
            images.every((entry) => entry.bpc === 1 && entry.color === 'gray'),
            JSON.stringify(images),
        ).toBe(true);
    });
});
