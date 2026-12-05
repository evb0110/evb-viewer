import {existsSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {copyFile, mkdir, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {inflateRawSync} from 'node:zlib';
import {GlobalFonts, createCanvas, loadImage} from '@napi-rs/canvas';
import {PDFDocument, PDFDict, PDFArray, PDFString, PDFName, StandardFonts} from 'pdf-lib';
import type {ElementHandle, Page} from 'puppeteer-core';
import {describe, expect, it, vi} from 'vitest';
import {decodeWorkspaceCheckpoint} from '@contracts/workspaceCheckpoint';
import {readAnnotationRecoveryDraft, readWorkspaceRecoveryRecords} from '@scripts/electron-run/electronRunWorkspaceCheckpoint';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {activateMenuItemAsUser, clickAsUser} from '@tests/e2e/electron/helpers/userInput';
import {
    createFixturePath,
    createScannedTextFixturePdf,
    readPdfCatalogWithPdfjs,
    readPdfMetadataWithQpdf,
    readPdfTextAnnotationRecords,
} from '@tests/e2e/electron/helpers/fixtures';
import {
    assertOcrPdfSemanticOutput,
    getActiveWorkspaceWorkingCopyPath,
    readDocumentBytes,
} from '@tests/e2e/electron/helpers/electronApiHelpers';
import {createStickyNoteWithPointer} from '@tests/e2e/electron/helpers/viewerAnnotations';
import {extractTextWithPdfjs} from '@electron/features/search/pdfjsPageTexts';
import {
    openDocumentSidebarTab,
    openPdfInApp,
    saveViaVisibleToolbar,
    waitForViewerInteractive,
    waitForWorkspaceHistorySettled,
    clickVisibleToolbarButton,
} from '@tests/e2e/electron/helpers/viewerCore';
import {waitForFunctionInPage} from '@tests/e2e/electron/helpers/pageRuntime';
import {readToolbarPageIndicator} from '@tests/e2e/electron/helpers/toolbarPageIndicator';
import {callWorkspaceCommand} from '@tests/e2e/electron/helpers/workspaceExpose';

GlobalFonts.registerFromPath(join(process.cwd(), 'scripts/fixtures/ocr-language-fonts/NotoSans-Regular.ttf'), 'EvbOcrJourneySans');
GlobalFonts.registerFromPath(join(process.cwd(), 'scripts/fixtures/ocr-language-fonts/NotoSerif-Regular.ttf'), 'EvbOcrJourneySerif');

const SCANNED_TEXT = 'Harbor lantern signal';
const SEARCHED_WORD = 'lantern';
const ACCEPTED_BOOKMARK = 'Accepted OCR bookmark';
const ACCEPTED_LABEL_PREFIX = 'Accepted-';
async function readCurrentDocumentText(page: Page) {
    const path = createFixturePath(`ocr-current-${Date.now()}.pdf`);
    await writeFile(path, await readDocumentBytes(page));
    try {
        return await extractTextWithPdfjs(path);
    } finally {
        await rm(path, {force: true});
    }
}

const OCR_TIMEOUT_MS = 180_000;
const ACTIVE_HOST = '.workspace-host[data-workspace-active="true"]';

interface IClosedDocumentOcrWatch {
    terminal: boolean;
    dialogSeen: boolean;
    stop: () => void;
}

type TOcrControlWindow = Window & {
    __closedDocumentOcrWatch?: IClosedDocumentOcrWatch;
};

const sessionFixture = createElectronE2ESessionFixture({
    sessionName: () => `e2e-ocr-journey-${Date.now()}`,
    restartBeforeEach: false,
});

/** Clicks, with real pointer input, the visible enabled button whose label or text matches `name`. */
async function clickVisibleButton(page: Page, scope: string, name: string | readonly string[], timeoutMs = 30_000) {
    const expectedNames = Array.isArray(name) ? [...name] : [name];
    const handle = await page.waitForFunction(
        (selector: string, labels: string[]) =>
            Array.from(document.querySelectorAll<HTMLButtonElement>(`${selector} button`)).find(
                (button) =>
                    labels.includes((button.getAttribute('aria-label') ?? button.textContent ?? '').trim()) &&
                    !button.disabled &&
                    button.checkVisibility(),
            ),
        {timeout: timeoutMs},
        scope,
        expectedNames,
    );
    await clickAsUser(page, handle.asElement() as ElementHandle<HTMLButtonElement>);
}

async function waitForBookmarkRow(page: Page, title: string) {
    await waitForFunctionInPage(
        page,
        (expected: string) =>
            Array.from(document.querySelectorAll<HTMLElement>('.pdf-bookmark-item-row, .document-bookmark-item__row')).some(
                (row) => row.checkVisibility() && row.textContent?.trim() === expected,
            ),
        {timeout: 30_000},
        title,
    );
}

async function acceptBookmarkAndPageLabel(page: Page) {
    await openDocumentSidebarTab(page, 'Bookmarks');
    await clickAsUser(page, `${ACTIVE_HOST} .document-bookmarks-toolbar__actions button`);
    await clickVisibleButton(page, ACTIVE_HOST, 'Add first bookmark');
    await page.waitForSelector('.pdf-bookmark-item-input', {visible: true});
    await page.keyboard.type(ACCEPTED_BOOKMARK);
    await page.keyboard.press('Enter');
    await waitForBookmarkRow(page, ACCEPTED_BOOKMARK);

    await openDocumentSidebarTab(page, 'Pages');
    const disclosure = `${ACTIVE_HOST} .pdf-sidebar-pages-disclosure`;
    if ((await page.$eval(disclosure, (button) => button.getAttribute('aria-expanded'))) !== 'true') {
        await clickAsUser(page, disclosure);
    }
    await clickAsUser(page, '#page-label-prefix-input');
    await page.keyboard.type(ACCEPTED_LABEL_PREFIX);
    await clickAsUser(page, `${ACTIVE_HOST} .pdf-sidebar-pages-primary-button`);
    await expect.poll(async () => (await readToolbarPageIndicator(page)).primaryText, {timeout: 15_000}).toBe(`${ACCEPTED_LABEL_PREFIX}1`);
}

async function completeOcrFromMenu(page: Page) {
    await clickVisibleButton(page, '.editor-global-toolbar-shell', 'More tools');
    const ocrItem = await page.waitForFunction(
        () =>
            Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(
                (item) =>
                    item.textContent?.trim() === 'OCR' &&
                    !item.hasAttribute('data-disabled') &&
                    item.getAttribute('aria-disabled') !== 'true' &&
                    item.checkVisibility(),
            ),
        {timeout: 30_000},
    );
    await clickAsUser(page, ocrItem.asElement() as ElementHandle<HTMLElement>);
    await page.waitForSelector('[role="dialog"]', {visible: true});
    await clickVisibleButton(page, '[role="dialog"]', 'Start OCR');
    await waitForFunctionInPage(
        page,
        () => document.querySelector('[role="dialog"]')?.textContent?.includes('OCR complete - PDF is now searchable') === true,
        {timeout: OCR_TIMEOUT_MS},
    );
    await clickVisibleButton(page, '[role="dialog"]', 'Close');
    await page.waitForSelector('[role="dialog"]', {hidden: true});
    await waitForViewerInteractive(page, 90_000);
}

async function waitForTextLayerWord(page: Page) {
    await waitForFunctionInPage(
        page,
        (host: string, word: string) =>
            document
                .querySelector(`${host} .page_container[data-page="1"] .text-layer[data-pdf-text-layer-ready="true"]`)
                ?.textContent?.toLocaleLowerCase()
                .includes(word) === true,
        {timeout: 30_000},
        ACTIVE_HOST,
        SEARCHED_WORD,
    );
}

/**
 * A scanned document long enough that its OCR run is still going when the
 * user moves on. With `finerLastPage` the last page is scanned at 216 DPI
 * rather than 144: OCR reads it at its own resolution, so Poppler renders it
 * in a run of its own (`-f N -l N`) instead of in one batch with the pages
 * before it, and a test can hold it while those pages finish.
 */
async function createScannedPagesFixturePdf(filename: string, pageCount: number, {finerLastPage = false} = {}) {
    const doc = await PDFDocument.create();
    doc.setCreationDate(new Date('2020-01-01T00:00:00Z'));
    doc.setModificationDate(new Date('2020-01-01T00:00:00Z'));
    for (let pageNumber = 1; pageNumber <= pageCount; pageNumber += 1) {
        const scale = finerLastPage && pageNumber === pageCount ? 1.5 : 1;
        const canvas = createCanvas(1224 * scale, 1584 * scale);
        const context = canvas.getContext('2d');
        context.scale(scale, scale);
        context.fillStyle = '#ffffff';
        context.fillRect(0, 0, canvas.width, canvas.height);
        context.fillStyle = '#111111';
        context.font = '40px EvbOcrJourneySans';
        for (let line = 0; line < 24; line += 1) {
            context.fillText(`${SCANNED_TEXT} page ${pageNumber} line ${line + 1}`, 90, 140 + line * 56);
        }
        const image = await doc.embedPng(canvas.toBuffer('image/png'));
        doc.addPage([612, 792]).drawImage(image, {
            x: 0,
            y: 0,
            width: 612,
            height: 792,
        });
    }
    const filePath = createFixturePath(filename);
    await writeFile(filePath, await doc.save());
    return filePath;
}

/**
 * Three pages whose existing text a PDF reader shows differently from what a
 * line-oriented reading of the content stream suggests. Page 1 shows its
 * heading after `Q` restores visible text from an earlier hidden object, page 2
 * starts with a comment that only looks like hidden text, and page 3 is a scan
 * under a hidden foreign OCR layer with no visible text.
 */
async function createExistingTextVisibilityFixturePdf(filename: string) {
    const doc = await PDFDocument.create();
    const font = await doc.embedFont(StandardFonts.Helvetica);
    const canvas = createCanvas(1224, 1584);
    const context = canvas.getContext('2d');
    context.fillStyle = '#ffffff';
    context.fillRect(0, 0, canvas.width, canvas.height);
    context.fillStyle = '#111111';
    context.font = '64px EvbOcrJourneySans';
    context.fillText('Quiet meadow anchor', 120, 800);
    const scan = await doc.embedPng(canvas.toBuffer('image/png'));
    const pageContents = [
        'q BT /F1 9 Tf 3 Tr 72 720 Td (stale hidden note) Tj ET Q\nBT /F1 36 Tf 72 400 Td (Harbor lantern signal) Tj ET',
        '% BT 3 Tr (fake hidden words) Tj ET\nBT /F1 36 Tf 72 400 Td (Copper weather beacon) Tj ET',
        'q 612 0 0 792 0 0 cm /Im0 Do Q\nBT /F1 32 Tf 3 Tr 60 392 Td (Qu1et rneadow anc) Tj ET',
    ];
    for (const content of pageContents) {
        const page = doc.addPage([612, 792]);
        page.node.setFontDictionary(PDFName.of('F1'), font.ref);
        page.node.setXObject(PDFName.of('Im0'), scan.ref);
        page.node.set(PDFName.of('Contents'), doc.context.register(doc.context.stream(content)));
    }
    const filePath = createFixturePath(filename);
    await writeFile(filePath, await doc.save());
    return filePath;
}

/**
 * Three pages matching scanned books that typeset vector folios or footnotes beside scans:
 * page 1 is born-digital text without a scan, page 2 is a body scan with a visible
 * painted page number in the top margin, and page 3 is a body scan with a visible
 * painted page number and a short vector footnote at the bottom.
 */
async function createHybridScannedFolioFixturePdf(filename: string) {
    const doc = await PDFDocument.create();
    const font = await doc.embedFont(StandardFonts.Helvetica);

    const renderBodyScan = async (label: string) => {
        const canvas = createCanvas(1126, 1800);
        const context = canvas.getContext('2d');
        context.fillStyle = '#ffffff';
        context.fillRect(0, 0, canvas.width, canvas.height);
        context.fillStyle = '#111111';
        context.font = '60px EvbOcrJourneySans';
        context.fillText(label, 80, 420);
        return doc.embedPng(canvas.toBuffer('image/png'));
    };

    const scanPage2 = await renderBodyScan('Quiet meadow anchor');
    const scanPage3 = await renderBodyScan('Harbor lantern signal');

    // Page 1: pure born-digital text (no raster scan).
    const p1 = doc.addPage([612, 792]);
    p1.node.setFontDictionary(PDFName.of('F1'), font.ref);
    p1.node.set(PDFName.of('Contents'), doc.context.register(doc.context.stream('BT /F1 24 Tf 72 600 Td (Copper weather beacon) Tj ET')));

    // Page 2: body scan (~64% area) + visible painted page number "8" in the top margin.
    const p2 = doc.addPage([612, 792]);
    p2.node.setFontDictionary(PDFName.of('F1'), font.ref);
    p2.node.setXObject(PDFName.of('Im0'), scanPage2.ref);
    p2.node.set(
        PDFName.of('Contents'),
        doc.context.register(doc.context.stream('BT /F1 12 Tf 72 748 Td (8) Tj ET\nq 468 0 0 660 72 60 cm /Im0 Do Q')),
    );

    // Page 3: body scan (~62% area) + visible painted page number "22" + short bottom footnote.
    const p3 = doc.addPage([612, 792]);
    p3.node.setFontDictionary(PDFName.of('F1'), font.ref);
    p3.node.setXObject(PDFName.of('Im0'), scanPage3.ref);
    p3.node.set(
        PDFName.of('Contents'),
        doc.context.register(
            doc.context.stream(
                'BT /F1 12 Tf 72 748 Td (22) Tj ET\nq 468 0 0 640 72 80 cm /Im0 Do Q\nBT /F1 12 Tf 72 42 Td (Original footnote preserved) Tj ET',
            ),
        ),
    );

    const filePath = createFixturePath(filename);
    await writeFile(filePath, await doc.save());
    return filePath;
}

/** A blank scan under another app's hidden reading of it: OCR finds no words on the page. */
async function createBlankScanUnderHiddenTextFixturePdf(filename: string) {
    const doc = await PDFDocument.create();
    const font = await doc.embedFont(StandardFonts.Helvetica);
    const canvas = createCanvas(1224, 1584);
    const context = canvas.getContext('2d');
    context.fillStyle = '#ffffff';
    context.fillRect(0, 0, canvas.width, canvas.height);
    const scan = await doc.embedPng(canvas.toBuffer('image/png'));
    const page = doc.addPage([612, 792]);
    page.node.setFontDictionary(PDFName.of('F1'), font.ref);
    page.node.setXObject(PDFName.of('Im0'), scan.ref);
    page.node.set(
        PDFName.of('Contents'),
        doc.context.register(
            doc.context.stream('q 612 0 0 792 0 0 cm /Im0 Do Q\nBT /F1 32 Tf 3 Tr 60 392 Td (Prior hidden reading) Tj ET'),
        ),
    );
    const filePath = createFixturePath(filename);
    await writeFile(filePath, await doc.save());
    return filePath;
}

/** Toggles one language chip in the OCR dialog and waits until its checkbox reflects `expectedChecked`. */
async function toggleOcrLanguageChip(page: Page, code: string, expectedChecked: boolean) {
    const toggle = await page.waitForFunction(
        (languageCode: string) => {
            const checkbox = Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"] [data-slot="item"]'))
                .find((item) => item.querySelector('.chip-code')?.textContent?.trim() === languageCode && item.checkVisibility())
                ?.querySelector<HTMLButtonElement>('[role="checkbox"]');
            return checkbox && !checkbox.disabled ? checkbox : null;
        },
        {timeout: 30_000},
        code,
    );
    await clickAsUser(page, toggle.asElement() as ElementHandle<HTMLButtonElement>);
    await waitForFunctionInPage(
        page,
        (languageCode: string, checked: string) =>
            Array.from(document.querySelectorAll('[role="dialog"] [data-slot="item"]')).some(
                (item) =>
                    item.querySelector('.chip-code')?.textContent?.trim() === languageCode &&
                    item.querySelector('[role="checkbox"]')?.getAttribute('aria-checked') === checked,
            ),
        {timeout: 10_000},
        code,
        expectedChecked ? 'true' : 'false',
    );
}

/** Promotes a secondary selected language chip to Primary via its one-click promote button. */
async function promoteOcrLanguageChip(page: Page, code: string) {
    const promoteButton = await page.waitForFunction(
        (languageCode: string) =>
            document
                .querySelector<HTMLElement>(`[role="dialog"] [data-language-code="${languageCode}"]`)
                ?.querySelector<HTMLButtonElement>('.chip-promote-button'),
        {timeout: 10_000},
        code,
    );
    await clickAsUser(page, promoteButton.asElement() as ElementHandle<HTMLButtonElement>);
    await waitForFunctionInPage(
        page,
        (languageCode: string) =>
            document.querySelector(`[role="dialog"] [data-language-code="${languageCode}"]`)?.getAttribute('data-primary') === 'true',
        {timeout: 10_000},
        code,
    );
}

/** Asserts that `document.activeElement` is the checkbox toggle button of the given language chip. */
async function expectFocusedOcrLanguageChip(page: Page, code: string) {
    await expect
        .poll(
            () =>
                page.evaluate((languageCode: string) => {
                    const expected = document.querySelector<HTMLButtonElement>(
                        `[role="dialog"] [data-language-code="${languageCode}"] .language-chip-toggle`,
                    );
                    return expected !== null && document.activeElement === expected;
                }, code),
            {timeout: 5_000},
        )
        .toBe(true);
}

/** Asserts that no language chip overflows horizontally and every visible promote button fits within its chip and dialog. */
async function expectOcrLanguageChipsWithinBounds(page: Page) {
    const layoutReport = await page.$eval('[role="dialog"]', (dialog) => {
        const dialogRect = dialog.getBoundingClientRect();
        const chips = Array.from(dialog.querySelectorAll<HTMLElement>('.language-chip')).filter((chip) => chip.checkVisibility());
        const overflowingChips = chips
            .filter((chip) => chip.scrollWidth > chip.clientWidth)
            .map((chip) => ({
                code: chip.getAttribute('data-language-code'),
                scrollWidth: chip.scrollWidth,
                clientWidth: chip.clientWidth,
            }));
        const promoteButtons = chips.flatMap((chip) => {
            const button = chip.querySelector<HTMLButtonElement>('.chip-promote-button');
            if (!button || !button.checkVisibility()) {
                return [];
            }
            const chipRect = chip.getBoundingClientRect();
            const buttonRect = button.getBoundingClientRect();
            const fitsChip =
                buttonRect.width > 0 &&
                buttonRect.height > 0 &&
                buttonRect.left >= chipRect.left - 0.5 &&
                buttonRect.right <= chipRect.right + 0.5 &&
                buttonRect.top >= chipRect.top - 0.5 &&
                buttonRect.bottom <= chipRect.bottom + 0.5;
            const fitsDialog =
                buttonRect.left >= dialogRect.left - 0.5 &&
                buttonRect.right <= dialogRect.right + 0.5 &&
                buttonRect.top >= dialogRect.top - 0.5 &&
                buttonRect.bottom <= dialogRect.bottom + 0.5;
            return [
                {
                    code: chip.getAttribute('data-language-code'),
                    fitsChip,
                    fitsDialog,
                },
            ];
        });
        return {
            chipCount: chips.length,
            overflowingChips,
            promoteButtons,
        };
    });
    expect(layoutReport.chipCount).toBeGreaterThan(0);
    expect(layoutReport.overflowingChips).toEqual([]);
    expect(layoutReport.promoteButtons.length).toBeGreaterThan(0);
    for (const button of layoutReport.promoteButtons) {
        expect(button).toEqual({
            code: button.code,
            fitsChip: true,
            fitsDialog: true,
        });
    }
}

/** Reads word/document.xml from a saved DOCX archive. */
async function readDocxDocumentXml(path: string) {
    const zip = await readFile(path);
    const endOfCentralDirectory = zip.lastIndexOf(Buffer.from([0x50, 0x4b, 0x05, 0x06]));
    let offset = zip.readUInt32LE(endOfCentralDirectory + 16);
    const entryCount = zip.readUInt16LE(endOfCentralDirectory + 10);
    for (let entry = 0; entry < entryCount; entry += 1) {
        const method = zip.readUInt16LE(offset + 10);
        const compressedSize = zip.readUInt32LE(offset + 20);
        const nameLength = zip.readUInt16LE(offset + 28);
        const extraLength = zip.readUInt16LE(offset + 30);
        const commentLength = zip.readUInt16LE(offset + 32);
        const localHeader = zip.readUInt32LE(offset + 42);
        const name = zip.toString('utf8', offset + 46, offset + 46 + nameLength);
        if (name === 'word/document.xml') {
            const dataStart = localHeader + 30 + zip.readUInt16LE(localHeader + 26) + zip.readUInt16LE(localHeader + 28);
            const data = zip.subarray(dataStart, dataStart + compressedSize);
            return (method === 8 ? inflateRawSync(data) : data).toString('utf8');
        }
        offset += 46 + nameLength + extraLength + commentLength;
    }
    throw new Error('word/document.xml is missing from the saved DOCX');
}

/** Extracts plain text from all `<w:t>` runs inside a DOCX `word/document.xml`. */
function extractDocxPlainText(xml: string) {
    return Array.from(xml.matchAll(/<w:t[^>]*>(.*?)<\/w:t>/gsu), (match) => match[1])
        .join(' ')
        .replace(/\s+/gu, ' ')
        .trim();
}

/**
 * Renders a 4-language scanned academic page (English, pointed Hebrew, polytonic Greek, Russian).
 * Pointed Hebrew is copied at 1:1 pixels from `pointed-hebrew-scan.png` (`וְהַטְהֶרֶה`) so niqqud
 * recognition stays independent of host font rasterization across macOS and Linux CI.
 */
async function createMultilingualAcademicFixturePdf(filename: string) {
    const pointedHebrew = await loadImage(join(process.cwd(), 'tests/fixtures/browser/rtl-ocr/pointed-hebrew-scan.png'));
    const width = pointedHebrew.width;
    const height = pointedHebrew.height;
    const canvas = createCanvas(width, height);
    const context = canvas.getContext('2d');
    context.fillStyle = '#ffffff';
    context.fillRect(0, 0, width, height);
    // Copy the pointed Hebrew line at 1:1 source pixels (no resampling) at matching body-text scale.
    context.drawImage(pointedHebrew, 350, 1555, 325, 90, 160, 420, 325, 90);
    context.fillStyle = '#111111';
    context.textBaseline = 'alphabetic';
    context.font = '48px EvbOcrJourneySerif';
    context.direction = 'ltr';
    context.textAlign = 'left';

    const lines: string[][] = [
        ['Comparative Philology and Classical Notes'],
        ['The Greek', 'λόγος', 'and', 'Ἀθῆναι', 'appear beside', 'καὶ'],
        ['Russian', 'слово', 'and', 'Москва', 'appear in modern studies.'],
        ['Parallel readings preserve all four scripts.'],
    ];
    const rowYs = [320, 620, 760, 900];
    const runGap = 24;
    lines.forEach((runs, row) => {
        let x = 160;
        const y = rowYs[row]!;
        for (const text of runs) {
            context.fillText(text, x, y);
            x += context.measureText(text).width + runGap;
        }
    });

    const doc = await PDFDocument.create();
    doc.setCreationDate(new Date('2026-12-01T00:00:00Z'));
    doc.setModificationDate(new Date('2026-12-01T00:00:00Z'));
    const scan = await doc.embedPng(canvas.toBuffer('image/png'));
    doc.addPage([612, 792]).drawImage(scan, {
        x: 0,
        y: 0,
        width: 612,
        height: 792,
    });
    const filePath = createFixturePath(filename);
    await writeFile(filePath, await doc.save());
    return filePath;
}

function countWord(text: string, word: string) {
    return text.toLocaleLowerCase().split(word).length - 1;
}

describe('Electron E2E - OCR journey', () => {
    it('preserves an accepted note through OCR cancel, crash recovery, resumed OCR and Save', async () => {
        let session = sessionFixture.getSession();
        const evidence = join(process.cwd(), '.devkit', session.name, 'ocr-note-recovery');
        await mkdir(evidence, {recursive: true});
        const sourcePath = await createScannedPagesFixturePdf('ocr-note-recovery.pdf', 6);
        const originalBytes = await readFile(sourcePath);
        await copyFile(sourcePath, join(evidence, 'input.pdf'));
        await openPdfInApp(session.page, sourcePath, 90_000);
        await waitForViewerInteractive(session.page, 90_000);
        await session.command('windowResize', [1440, 900]);
        const marker = 'Accepted note survives cancelled and resumed OCR';
        await createStickyNoteWithPointer(
            session.page,
            marker,
            {
                x: 0.8,
                y: 0.1,
            },
            1,
            {allowClearPointSearch: true},
        );
        const workingPath = await getActiveWorkspaceWorkingCopyPath(session.page);
        await writeFile(join(evidence, 'before-ocr.pdf'), await readDocumentBytes(session.page, workingPath));

        async function startAllPagesOcr(page: Page) {
            await clickVisibleButton(page, '#editor-global-toolbar-host', 'OCR');
            const allPages = await page.waitForFunction(
                () =>
                    Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"] label')).find(
                        (label) => label.textContent?.trim() === 'All pages (6)' && label.checkVisibility(),
                    ),
                {timeout: 30_000},
            );
            await clickAsUser(page, allPages.asElement() as ElementHandle<HTMLElement>);
            await clickVisibleButton(page, '[role="dialog"]', 'Start OCR');
        }

        await startAllPagesOcr(session.page);
        await clickVisibleButton(session.page, '[role="dialog"]', 'Cancel OCR');
        await session.page.waitForFunction(
            () =>
                Array.from(document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')).some(
                    (button) => button.textContent?.trim() === 'Start OCR' && !button.disabled,
                ),
            {timeout: 30_000},
        );
        await clickVisibleButton(session.page, '[role="dialog"]', 'Close');
        expect(await readFile(sourcePath)).toEqual(originalBytes);

        await expect
            .poll(
                async () => {
                    const checkpoint = readWorkspaceRecoveryRecords(session.name)
                        .map((record) => decodeWorkspaceCheckpoint(record.checkpoint))
                        .find(Boolean);
                    const recovery = checkpoint?.tabs.find((tab) => tab.workingCopyRef === workingPath)?.annotationRecovery;
                    if (!recovery) {
                        return false;
                    }
                    const payload = JSON.parse(readAnnotationRecoveryDraft(session.name, recovery.artifactId) ?? '{}') as {
                        payload?: {entities?: Array<{contents?: string}>};
                    };
                    const notePresent = payload.payload?.entities?.some((entity) => entity.contents === marker) ?? false;
                    if (notePresent) {
                        await writeFile(join(evidence, 'workspace-before-crash.json'), JSON.stringify(checkpoint, null, 2));
                        await writeFile(join(evidence, 'annotation-recovery.json'), JSON.stringify(payload));
                    }
                    return notePresent;
                },
                {timeout: 30_000},
            )
            .toBe(true);

        session = await sessionFixture.restart({
            clean: false,
            hard: true,
        });
        await waitForViewerInteractive(session.page, 90_000);
        await session.command('windowResize', [1440, 900]);
        expect(await getActiveWorkspaceWorkingCopyPath(session.page)).toBe(workingPath);
        await openDocumentSidebarTab(session.page, 'Annotations');
        await session.page.waitForFunction(
            (text: string) =>
                Array.from(document.querySelectorAll('.notes-panel .note-item')).some((item) => item.textContent?.includes(text)),
            {timeout: 30_000},
            marker,
        );
        await writeFile(join(evidence, 'after-recovery.pdf'), await readDocumentBytes(session.page, workingPath));
        await session.page.screenshot({path: join(evidence, 'recovered-note.png')});

        await startAllPagesOcr(session.page);
        await session.page.waitForFunction(
            () => document.querySelector('[role="dialog"]')?.textContent?.includes('OCR complete - PDF is now searchable'),
            {timeout: OCR_TIMEOUT_MS},
        );
        await clickVisibleButton(session.page, '[role="dialog"]', 'Close');
        await waitForViewerInteractive(session.page, 90_000);
        await writeFile(join(evidence, 'after-resumed-ocr.pdf'), await readDocumentBytes(session.page, workingPath));
        await session.page.screenshot({path: join(evidence, 'after-resumed-ocr.png')});
        await saveViaVisibleToolbar(session.page, 90_000);
        await copyFile(sourcePath, join(evidence, 'saved.pdf'));
        const records = await readPdfTextAnnotationRecords(sourcePath);
        await writeFile(join(evidence, 'saved-annotations.json'), JSON.stringify(records, null, 2));
        expect(records).toEqual(expect.arrayContaining([expect.objectContaining({contents: marker})]));
        const pages = await extractTextWithPdfjs(sourcePath);
        expect(pages).toHaveLength(6);
        for (const page of pages) {
            expect(page.text.toLocaleLowerCase()).toContain(SEARCHED_WORD);
        }
        await sessionFixture.resetForE2E();
    }, 420_000);

    it('makes a scanned page searchable, saves it, and finds a recognized word after reopening', async () => {
        const session = sessionFixture.getSession();
        const {page} = session;
        const sourcePath = await createScannedTextFixturePdf('ocr-journey-scan.pdf', SCANNED_TEXT, '60px EvbOcrJourneySans');
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForViewerInteractive(page, 90_000);

        await session.command('windowResize', [1180, 700]);
        // English is the preselected recognition language.
        await clickVisibleToolbarButton(page, 'OCR');
        await page.waitForSelector('[role="dialog"]', {visible: true});
        const dialogLayout = await page.$eval('[role="dialog"]', (dialog) => {
            const scrollableElements = Array.from(dialog.querySelectorAll<HTMLElement>('*')).filter((element) => {
                const overflowY = window.getComputedStyle(element).overflowY;
                return element.scrollHeight > element.clientHeight && (overflowY === 'auto' || overflowY === 'scroll');
            });
            return {
                width: dialog.getBoundingClientRect().width,
                hasNestedScrollRegions: scrollableElements.some((element) =>
                    scrollableElements.some((parent) => parent !== element && parent.contains(element)),
                ),
            };
        });
        expect(dialogLayout.width).toBeGreaterThanOrEqual(900);
        expect(dialogLayout.hasNestedScrollRegions).toBe(false);

        await clickVisibleButton(page, '[role="dialog"]', 'Start OCR');
        await waitForFunctionInPage(
            page,
            () =>
                document.querySelector('[role="dialog"]')?.textContent?.includes('OCR complete - PDF is now searchable') === true ||
                Boolean(document.querySelector('[role="dialog"] .error-text')?.textContent?.trim()),
            {timeout: OCR_TIMEOUT_MS},
        );
        expect(await page.$eval('[role="dialog"]', (dialog) => dialog.textContent)).toContain('OCR complete - PDF is now searchable');
        await clickVisibleButton(page, '[role="dialog"]', 'Close');
        await page.waitForSelector('[role="dialog"]', {hidden: true});
        await waitForTextLayerWord(page);

        await saveViaVisibleToolbar(page, 90_000);
        expect(await assertOcrPdfSemanticOutput(sourcePath, SCANNED_TEXT)).toContain(SEARCHED_WORD);

        await clickVisibleButton(page, 'body', 'Close Tab');
        await page.waitForSelector(`${ACTIVE_HOST} .page_container`, {hidden: true});
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForViewerInteractive(page, 90_000);

        await openDocumentSidebarTab(page, 'Search');
        await clickAsUser(page, `${ACTIVE_HOST} .document-search-bar input`);
        await page.keyboard.type(SEARCHED_WORD);
        await page.keyboard.press('Enter');
        await waitForFunctionInPage(
            page,
            (host: string, word: string) =>
                Array.from(document.querySelectorAll(`${host} .document-search-result`)).some((result) =>
                    result.textContent?.toLocaleLowerCase().includes(word),
                ),
            {timeout: 30_000},
            ACTIVE_HOST,
            SEARCHED_WORD,
        );
        await clickAsUser(page, `${ACTIVE_HOST} .document-search-result`);
        await page.waitForSelector(`${ACTIVE_HOST} .pdf-search-highlight--current`, {visible: true});
    });

    // Accepted bookmark and page-label edits are renderer state until Save. An
    // OCR run replaces the working copy, so these edits must travel with the
    // OCR output: they stay on screen after the run and are written by Save.
    it('keeps accepted bookmark and page-label edits through OCR, on screen and in the saved file', async () => {
        const session = await sessionFixture.resetForE2E();
        const {page} = session;
        const sourcePath = await createScannedTextFixturePdf('ocr-metadata-scan.pdf', SCANNED_TEXT, '60px EvbOcrJourneySans');
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForViewerInteractive(page, 90_000);
        await session.command('windowResize', [1200, 700]);

        await acceptBookmarkAndPageLabel(page);

        await completeOcrFromMenu(page);

        await waitForTextLayerWord(page);
        expect((await readToolbarPageIndicator(page)).primaryText).toBe(`${ACCEPTED_LABEL_PREFIX}1`);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await waitForBookmarkRow(page, ACCEPTED_BOOKMARK);

        await saveViaVisibleToolbar(page, 90_000, sourcePath);
        const catalog = await readPdfCatalogWithPdfjs(sourcePath);
        expect(catalog.pageLabels?.[0]).toBe(`${ACCEPTED_LABEL_PREFIX}1`);
        const {outlines} = await readPdfMetadataWithQpdf(sourcePath);
        expect(outlines.map((item) => item.title)).toEqual([ACCEPTED_BOOKMARK]);
        expect(await assertOcrPdfSemanticOutput(sourcePath, SCANNED_TEXT)).toContain(SEARCHED_WORD);
        await clickVisibleButton(page, 'body', 'Close Tab');
        await page.waitForSelector(`${ACTIVE_HOST} .page_container`, {hidden: true});
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForViewerInteractive(page, 90_000);
        expect((await readToolbarPageIndicator(page)).primaryText).toBe(`${ACCEPTED_LABEL_PREFIX}1`);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await waitForBookmarkRow(page, ACCEPTED_BOOKMARK);
        const evidence = await mkdtemp(join(tmpdir(), 'evb-ocr-metadata-'));
        await copyFile(sourcePath, join(evidence, 'saved.pdf'));
        await page.screenshot({path: join(evidence, 'reopened.png')});
        console.info(`OCR metadata evidence: ${evidence}`);
    }, 420_000);

    it('retains untouched remote, launch and named outline intent through OCR and Save', async () => {
        const {page} = await sessionFixture.resetForE2E();
        const sourcePath = await createScannedTextFixturePdf('ocr-source-intent.pdf', SCANNED_TEXT, '60px EvbOcrJourneySans');
        const pdf = await PDFDocument.load(await readFile(sourcePath));
        const outlines = pdf.context.obj({Type: PDFName.of('Outlines')});
        const outlinesRef = pdf.context.register(outlines);
        const definitions = [
            {
                Title: PDFString.of('Remote'),
                A: {
                    S: PDFName.of('GoToR'),
                    F: PDFString.of('other.pdf'),
                    D: PDFString.of('remote-chapter'),
                    NewWindow: true,
                },
            },
            {
                Title: PDFString.of('Launch'),
                A: {
                    S: PDFName.of('Launch'),
                    F: PDFString.of('tool.exe'),
                },
            },
            {
                Title: PDFString.of('Named'),
                Dest: PDFString.of('chapter'),
            },
        ];
        const nodes = definitions.map((definition) => {
            const node = pdf.context.obj({
                ...definition,
                Parent: outlinesRef,
            });
            return {
                node,
                ref: pdf.context.register(node),
            };
        });
        nodes.forEach(({node}, index) => {
            if (index > 0) {
                node.set(PDFName.of('Prev'), nodes[index - 1]!.ref);
            }
            if (index + 1 < nodes.length) {
                node.set(PDFName.of('Next'), nodes[index + 1]!.ref);
            }
        });
        outlines.set(PDFName.of('First'), nodes[0]!.ref);
        outlines.set(PDFName.of('Last'), nodes.at(-1)!.ref);
        outlines.set(PDFName.of('Count'), pdf.context.obj(3));
        pdf.catalog.set(PDFName.of('Outlines'), outlinesRef);
        pdf.catalog.set(PDFName.of('Dests'), pdf.context.obj({chapter: [pdf.getPages()[0]!.ref, PDFName.of('FitH'), null]}));
        await writeFile(sourcePath, await pdf.save());
        const readIntent = async () => {
            const document = await PDFDocument.load(await readFile(sourcePath));
            let node = document.catalog.lookup(PDFName.of('Outlines'), PDFDict).lookup(PDFName.of('First'), PDFDict);
            return Array.from({length: 3}, (_, index) => {
                const intent = {
                    action: node.get(PDFName.of('A'))?.toString(),
                    dest: node.get(PDFName.of('Dest'))?.toString(),
                };
                if (index < 2) {
                    node = node.lookup(PDFName.of('Next'), PDFDict);
                }
                return intent;
            });
        };
        const expected = await readIntent();
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForViewerInteractive(page, 90_000);
        await openDocumentSidebarTab(page, 'Bookmarks');
        for (const title of ['Remote', 'Launch', 'Named']) {
            await waitForBookmarkRow(page, title);
        }
        await clickVisibleButton(page, '.editor-global-toolbar-shell', 'More tools');
        const item = await page.waitForFunction(() =>
            Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(
                (item) => item.textContent?.trim() === 'OCR' && item.checkVisibility(),
            ),
        );
        await clickAsUser(page, item.asElement() as ElementHandle<HTMLElement>);
        await page.waitForSelector('[role="dialog"]', {visible: true});
        await clickVisibleButton(page, '[role="dialog"]', 'Start OCR');
        await waitForFunctionInPage(
            page,
            () => document.querySelector('[role="dialog"]')?.textContent?.includes('OCR complete - PDF is now searchable') === true,
            {timeout: OCR_TIMEOUT_MS},
        );
        await clickVisibleButton(page, '[role="dialog"]', 'Close');
        await page.waitForSelector('[role="dialog"]', {hidden: true});
        await waitForViewerInteractive(page, 90_000);
        await saveViaVisibleToolbar(page, 90_000, sourcePath);
        expect(await readIntent()).toEqual(expected);
        const saved = await PDFDocument.load(await readFile(sourcePath));
        const destination = saved.catalog.lookup(PDFName.of('Dests'), PDFDict).lookup(PDFName.of('chapter'), PDFArray).asArray();
        expect(destination.slice(1).map((value) => value.toString())).toEqual(['/FitH', 'null']);
        await clickVisibleButton(page, 'body', 'Close Tab');
        await page.waitForSelector(`${ACTIVE_HOST} .page_container`, {hidden: true});
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForViewerInteractive(page, 90_000);
        await openDocumentSidebarTab(page, 'Bookmarks');
        for (const title of ['Remote', 'Launch', 'Named']) {
            await waitForBookmarkRow(page, title);
        }
        const evidence = join(process.cwd(), '.devkit/core3-r3/media/ocr-source-intent');
        await mkdir(evidence, {recursive: true});
        await copyFile(sourcePath, join(evidence, 'saved.pdf'));
        await page.screenshot({path: join(evidence, 'reopened.png')});
    }, 420_000);

    it('review-b6zk preserves a label accepted during background OCR', async () => {
        const session = await sessionFixture.resetForE2E();
        const {page} = session;
        const sourcePath = await createScannedPagesFixturePdf('ocr-live-metadata.pdf', 20);
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForViewerInteractive(page, 90_000);
        await session.command('windowResize', [1200, 700]);

        await acceptBookmarkAndPageLabel(page);

        const running = callWorkspaceCommand(page, 'runAgentAction', [
            'ocr.start',
            {
                pageRange: 'all',
                supersessionPolicy: 'replace-evb',
                open: false,
            },
        ]);
        const settled = running.then(
            (value) => value,
            (error) => ({error: String(error)}),
        );
        await vi.waitFor(
            async () => {
                const status = await callWorkspaceCommand<{
                    ocr?: {
                        isRunning?: boolean;
                        processedCount?: number;
                        totalPages?: number;
                    };
                }>(page, 'runAgentAction', ['ocr.status', {}]);
                expect(status.value?.ocr?.isRunning).toBe(true);
                expect(status.value?.ocr?.processedCount ?? 0).toBeGreaterThan(0);
                expect(status.value?.ocr?.processedCount ?? 0).toBeLessThan((status.value?.ocr?.totalPages ?? 0) - 3);
                console.info('REVIEW_PROCESSING ' + JSON.stringify(status.value?.ocr));
            },
            {timeout: 30_000},
        );
        expect(await page.$$eval('[role="dialog"]', (dialogs) => dialogs.some((dialog) => (dialog as HTMLElement).checkVisibility()))).toBe(
            false,
        );
        await clickAsUser(page, '#page-label-prefix-input');
        await activateMenuItemAsUser(page, {accelerator: 'CmdOrCtrl+A'});
        // Menu activation acknowledges the request before selection reaches the field.
        await waitForFunctionInPage(page, () => {
            const input = document.activeElement;
            return (
                input instanceof HTMLInputElement &&
                input.id === 'page-label-prefix-input' &&
                input.selectionStart === 0 &&
                input.selectionEnd === input.value.length
            );
        });
        await page.keyboard.type('Late-');
        await clickAsUser(page, `${ACTIVE_HOST} .pdf-sidebar-pages-primary-button`);
        await expect.poll(async () => (await readToolbarPageIndicator(page)).primaryText, {timeout: 15_000}).toBe('Late-1');
        console.info('REVIEW_LATE_ACCEPTED Late-1');
        await settled;
        await vi.waitFor(
            async () => {
                const status = await callWorkspaceCommand<{ocr?: {isRunning?: boolean}}>(page, 'runAgentAction', ['ocr.status', {}]);
                expect(status.value?.ocr?.isRunning).toBe(false);
            },
            {timeout: OCR_TIMEOUT_MS},
        );
        await waitForViewerInteractive(page, 90_000);
        await waitForTextLayerWord(page);
        const displayed = (await readToolbarPageIndicator(page)).primaryText;
        await saveViaVisibleToolbar(page, 90_000, sourcePath);
        const labels = (await readPdfCatalogWithPdfjs(sourcePath)).pageLabels;
        await mkdir(join(process.cwd(), '.devkit/core3-r3'), {recursive: true});
        await copyFile(sourcePath, join(process.cwd(), '.devkit/core3-r3/late-ocr-saved.pdf'));
        await page.screenshot({path: join(process.cwd(), '.devkit/core3-r3/late-ocr.png')});
        await clickVisibleButton(page, 'body', 'Close Tab');
        await page.waitForSelector(`${ACTIVE_HOST} .page_container`, {hidden: true});
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForViewerInteractive(page, 90_000);
        const reopened = (await readToolbarPageIndicator(page)).primaryText;
        await page.screenshot({path: join(process.cwd(), '.devkit/core3-r3/late-ocr-reopened.png')});
        console.info(
            'REVIEW_LATE_RESULT ' +
                JSON.stringify({
                    displayed,
                    labels,
                    reopened,
                }),
        );
        expect(displayed, 'OCR must retain an edit accepted while it was recognizing pages').toBe('Late-1');
        expect(labels?.[0]).toBe('Late-1');
    }, 420_000);

    it('review-b6yh preserves accepted metadata after OCR Save Undo Save', async () => {
        const session = await sessionFixture.resetForE2E();
        const {page} = session;
        const sourcePath = await createScannedTextFixturePdf('ocr-save-undo-metadata-scan.pdf', SCANNED_TEXT, '60px EvbOcrJourneySans');
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForViewerInteractive(page, 90_000);
        await session.command('windowResize', [1200, 700]);

        await acceptBookmarkAndPageLabel(page);

        await completeOcrFromMenu(page);

        await waitForTextLayerWord(page);
        expect((await readToolbarPageIndicator(page)).primaryText).toBe(`${ACCEPTED_LABEL_PREFIX}1`);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await waitForBookmarkRow(page, ACCEPTED_BOOKMARK);

        await saveViaVisibleToolbar(page, 90_000, sourcePath);
        await activateMenuItemAsUser(page, {accelerator: 'CmdOrCtrl+Z'});
        await expect
            .poll(
                async () => {
                    return (await readCurrentDocumentText(page))[0]?.text.includes(SEARCHED_WORD) ?? false;
                },
                {timeout: 60_000},
            )
            .toBe(false);
        await waitForWorkspaceHistorySettled(page);
        await waitForViewerInteractive(page, 90_000);
        const evidence = await mkdtemp(join(tmpdir(), 'evb-save-undo-save-'));
        console.info(`Save Undo Save evidence: ${evidence}`);
        const afterUndo = (await readToolbarPageIndicator(page)).primaryText;
        const rows = await page.$$eval('.pdf-bookmark-item-row, .document-bookmark-item__row', (rows) =>
            rows.filter((row) => (row as HTMLElement).checkVisibility()).map((row) => row.textContent?.trim()),
        );
        await page.screenshot({path: join(evidence, 'after-undo.png')});
        console.info(
            'REVIEW_UNDO ' +
                JSON.stringify({
                    afterUndo,
                    rows,
                }),
        );
        expect(afterUndo, 'Undo OCR must preserve metadata accepted before OCR').toBe(`${ACCEPTED_LABEL_PREFIX}1`);
        expect(rows).toContain(ACCEPTED_BOOKMARK);
        await saveViaVisibleToolbar(page, 90_000, sourcePath);
        const saved = await readPdfCatalogWithPdfjs(sourcePath);
        const {outlines} = await readPdfMetadataWithQpdf(sourcePath);
        console.info(
            'REVIEW_SAVE_UNDO_SAVE ' +
                JSON.stringify({
                    labels: saved.pageLabels,
                    titles: outlines.map((item) => item.title),
                }),
        );
        await copyFile(sourcePath, join(evidence, 'saved.pdf'));
        expect(saved.pageLabels?.[0], 'Save after Undo OCR must persist the retained accepted label').toBe(`${ACCEPTED_LABEL_PREFIX}1`);
        expect(outlines.map((item) => item.title)).toEqual([ACCEPTED_BOOKMARK]);
    }, 420_000);

    // #928 F1: the pages OCR may replace are the pages whose existing text is
    // only hidden, read the way a PDF reader paints them.
    it('by default recognizes every scanned page, replaces its hidden OCR and keeps born-digital text', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            hard: true,
            sessionName: () => `e2e-ocr-existing-text-${Date.now()}`,
        });
        const {page} = session;
        const sourcePath = await createExistingTextVisibilityFixturePdf('ocr-existing-text-visibility.pdf');
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForViewerInteractive(page, 90_000);
        await session.command('windowResize', [1440, 900]);

        await clickVisibleButton(page, '#editor-global-toolbar-host', 'OCR');
        await page.waitForSelector('[role="dialog"]', {visible: true});
        // The user changes nothing: the whole document and a fresh recognition are the defaults.
        // Each checked option by its accessible name: card options carry it as
        // aria-label, list options in their label.
        const checkedOptions = await page.$$eval('[role="dialog"] [role="radio"][aria-checked="true"]', (radios) =>
            radios.map(
                (radio) =>
                    radio.getAttribute('aria-label') ??
                    document.querySelector(`label[for="${CSS.escape(radio.id)}"]`)?.textContent?.trim() ??
                    '',
            ),
        );
        expect(checkedOptions).toEqual(expect.arrayContaining(['All pages (3)', 'Recognize scanned text again']));
        await clickVisibleButton(page, '[role="dialog"]', 'Start OCR');
        await waitForFunctionInPage(page, () => document.querySelector('[role="dialog"]')?.textContent?.includes('OCR complete') === true, {
            timeout: OCR_TIMEOUT_MS,
        });
        // Preserving a page's own text is the outcome asked for, not a failure.
        expect(await page.$eval('[role="dialog"]', (dialog) => dialog.textContent ?? '')).toContain('OCR complete - PDF is now searchable');
        await clickVisibleButton(page, '[role="dialog"]', 'Close');
        await page.waitForSelector('[role="dialog"]', {hidden: true});
        await saveViaVisibleToolbar(page, 90_000);

        const savedPages = await extractTextWithPdfjs(sourcePath);
        expect(
            {
                restoredVisibleHeading: countWord(savedPages[0]?.text ?? '', 'lantern'),
                restoredPageHiddenNote: countWord(savedPages[0]?.text ?? '', 'stale hidden note'),
                commentedPageHeading: countWord(savedPages[1]?.text ?? '', 'beacon'),
                repairedScanWord: countWord(savedPages[2]?.text ?? '', 'meadow'),
                repairedScanStaleWord: countWord(savedPages[2]?.text ?? '', 'rneadow'),
            },
            JSON.stringify(savedPages),
        ).toEqual({
            restoredVisibleHeading: 1,
            restoredPageHiddenNote: 1,
            commentedPageHeading: 1,
            repairedScanWord: 1,
            repairedScanStaleWord: 0,
        });
    }, 300_000);

    it('recognizes scanned pages that carry a painted page number or sparse vector overlay without duplicating painted text', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            hard: true,
            sessionName: () => `e2e-ocr-hybrid-folio-${Date.now()}`,
        });
        const {page} = session;
        const sourcePath = await createHybridScannedFolioFixturePdf('ocr-hybrid-scanned-folio.pdf');
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForViewerInteractive(page, 90_000);
        await session.command('windowResize', [1440, 900]);

        await clickVisibleButton(page, '#editor-global-toolbar-host', 'OCR');
        await page.waitForSelector('[role="dialog"]', {visible: true});
        await clickVisibleButton(page, '[role="dialog"]', 'Start OCR');
        await waitForFunctionInPage(page, () => document.querySelector('[role="dialog"]')?.textContent?.includes('OCR complete') === true, {
            timeout: OCR_TIMEOUT_MS,
        });
        expect(await page.$eval('[role="dialog"]', (dialog) => dialog.textContent ?? '')).toContain('OCR complete - PDF is now searchable');
        await clickVisibleButton(page, '[role="dialog"]', 'Close');
        await page.waitForSelector('[role="dialog"]', {hidden: true});
        await saveViaVisibleToolbar(page, 90_000);

        const assertExpectedCounts = (savedPages: Awaited<ReturnType<typeof extractTextWithPdfjs>>) => {
            expect(
                {
                    nativePageKeptOnce: countWord(savedPages[0]?.text ?? '', 'beacon'),
                    folioScanBodyRecognized: countWord(savedPages[1]?.text ?? '', 'meadow'),
                    folioNumberNotDuplicated: countWord(savedPages[1]?.text ?? '', '8'),
                    footnoteScanBodyRecognized: countWord(savedPages[2]?.text ?? '', 'lantern'),
                    footnoteNumberNotDuplicated: countWord(savedPages[2]?.text ?? '', '22'),
                    footnoteTextNotDuplicated: countWord(savedPages[2]?.text ?? '', 'footnote'),
                },
                JSON.stringify(savedPages),
            ).toEqual({
                nativePageKeptOnce: 1,
                folioScanBodyRecognized: 1,
                folioNumberNotDuplicated: 1,
                footnoteScanBodyRecognized: 1,
                footnoteNumberNotDuplicated: 1,
                footnoteTextNotDuplicated: 1,
            });
        };

        assertExpectedCounts(await extractTextWithPdfjs(sourcePath));

        // Repeat OCR ("Recognize scanned text again") must still preserve painted folios and footnotes once.
        await clickVisibleButton(page, '#editor-global-toolbar-host', 'OCR');
        await page.waitForSelector('[role="dialog"]', {visible: true});
        await clickVisibleButton(page, '[role="dialog"]', 'Start OCR');
        await waitForFunctionInPage(page, () => document.querySelector('[role="dialog"]')?.textContent?.includes('OCR complete') === true, {
            timeout: OCR_TIMEOUT_MS,
        });
        await clickVisibleButton(page, '[role="dialog"]', 'Close');
        await page.waitForSelector('[role="dialog"]', {hidden: true});
        await saveViaVisibleToolbar(page, 90_000);

        assertExpectedCounts(await extractTextWithPdfjs(sourcePath));
    });

    it('keeps the hidden text of a page OCR reads without words and tells the user why nothing changed', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            hard: true,
            sessionName: () => `e2e-ocr-no-text-${Date.now()}`,
        });
        const {page} = session;
        const sourcePath = await createBlankScanUnderHiddenTextFixturePdf('ocr-blank-scan-hidden-text.pdf');
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForViewerInteractive(page, 90_000);
        await session.command('windowResize', [1440, 900]);

        await clickVisibleButton(page, '#editor-global-toolbar-host', 'OCR');
        await page.waitForSelector('[role="dialog"]', {visible: true});
        // The default replaces every hidden reading, another app's included.
        const checkedOptions = await page.$$eval('[role="dialog"] [role="radio"][aria-checked="true"]', (radios) =>
            radios.map((radio) => radio.getAttribute('aria-label') ?? ''),
        );
        expect(checkedOptions).toContain('Recognize scanned text again');
        await clickVisibleButton(page, '[role="dialog"]', 'Start OCR');
        const notice = await page.waitForFunction(
            () => {
                const text = document.querySelector<HTMLElement>('[role="dialog"] .error-text');
                return text?.checkVisibility() ? text.textContent?.trim() : undefined;
            },
            {timeout: OCR_TIMEOUT_MS},
        );
        expect(await notice.jsonValue()).toBe('Page 1: no text was recognized; the page was left unchanged.');

        const [onlyPage] = await readCurrentDocumentText(page);
        expect(countWord(onlyPage?.text ?? '', 'prior hidden reading'), JSON.stringify(onlyPage)).toBe(1);
    });

    // #969: closing the last document while OCR runs leaves an empty, usable New Tab.
    it('leaves no OCR dialog over New Tab when the final document closes during OCR', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            hard: true,
            sessionName: () => `e2e-ocr-close-final-tab-${Date.now()}`,
        });
        const {page} = session;
        const sourcePath = createFixturePath('ocr-close-final-tab-scan.pdf');
        await copyFile(join(process.cwd(), 'tests/fixtures/release/scan-cleanup-four-page-grayscale.pdf'), sourcePath);
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForViewerInteractive(page, 90_000);
        await session.command('windowResize', [1440, 900]);

        await clickVisibleButton(page, '#editor-global-toolbar-host', 'OCR');
        await page.waitForSelector('[role="dialog"]', {visible: true});
        const allPagesOption = await page.waitForFunction(
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"] label')).find(
                    (label) => label.textContent?.trim() === 'All pages (4)' && label.checkVisibility(),
                ),
            {timeout: 30_000},
        );
        await clickAsUser(page, allPagesOption.asElement() as ElementHandle<HTMLElement>);
        await clickVisibleButton(page, '[role="dialog"]', 'Start OCR');
        await page.waitForSelector('xpath///*[@role="dialog"]//button[normalize-space()="Cancel OCR"]', {visible: true});
        await waitForFunctionInPage(
            page,
            () => {
                const text = document.querySelector('[role="dialog"] .ocr-progress-panel .progress-text')?.textContent?.trim() ?? '';
                return /^Processing pages: \d+\/4 completed$/u.test(text);
            },
            {timeout: OCR_TIMEOUT_MS},
        );

        // Once the tab shows no document, no frame until the run ends, or after, may show a dialog.
        await page.evaluate((host: string) => {
            const testWindow = window as TOcrControlWindow;
            const watch: IClosedDocumentOcrWatch = {
                terminal: false,
                dialogSeen: false,
                stop: () => {},
            };
            let frame = 0;
            const sample = () => {
                watch.dialogSeen ||=
                    document.querySelector(`${host} .page_container`) === null &&
                    Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"]')).some((dialog) => dialog.checkVisibility());
                frame = requestAnimationFrame(sample);
            };
            const stopObserving = window.electronAPI!.ocr.onComplete(() => {
                watch.terminal = true;
            });
            watch.stop = () => {
                cancelAnimationFrame(frame);
                stopObserving();
            };
            testWindow.__closedDocumentOcrWatch = watch;
            sample();
        }, ACTIVE_HOST);
        try {
            await activateMenuItemAsUser(page, {accelerator: 'CmdOrCtrl+W'});
            await page.waitForSelector(`${ACTIVE_HOST} .page_container`, {
                hidden: true,
                timeout: 30_000,
            });
            await waitForFunctionInPage(page, () => (window as TOcrControlWindow).__closedDocumentOcrWatch?.terminal === true, {
                timeout: OCR_TIMEOUT_MS,
            });
            await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
            const dialogSeen = await page.evaluate(() => (window as TOcrControlWindow).__closedDocumentOcrWatch?.dialogSeen);
            expect(dialogSeen, 'an OCR dialog showed over New Tab after its document closed').toBe(false);
        } finally {
            await page.evaluate(() => {
                (window as TOcrControlWindow).__closedDocumentOcrWatch?.stop();
                delete (window as TOcrControlWindow).__closedDocumentOcrWatch;
            });
        }

        // New Tab takes real input.
        await clickAsUser(page, `${ACTIVE_HOST} .empty-state .rail-item`);
        await page.waitForSelector(`${ACTIVE_HOST} .empty-state .rail-item.is-active`, {visible: true});

        // A good document opens untouched by the cancelled run.
        const goodPath = await createScannedTextFixturePdf('ocr-close-final-tab-next.pdf', SCANNED_TEXT, '60px EvbOcrJourneySans');
        await openPdfInApp(page, goodPath, 90_000);
        await waitForViewerInteractive(page, 90_000);
        expect(await page.$$eval('[role="dialog"]', (dialogs) => dialogs.some((dialog) => (dialog as HTMLElement).checkVisibility()))).toBe(
            false,
        );
        await clickVisibleButton(page, '#editor-global-toolbar-host', 'OCR');
        await page.waitForSelector('xpath///*[@role="dialog"]//button[normalize-space()="Start OCR" and not(@disabled)]', {visible: true});
        expect(await page.$eval('[role="dialog"]', (dialog) => dialog.textContent ?? '')).not.toContain('OCR complete');
    }, 300_000);

    it('supports 4-language Primary-aware selection, promotion, diacritic-insensitive search, text layer and DOCX export', async () => {
        const scratch = await mkdtemp(join(tmpdir(), 'ocr-multilingual-ux-'));
        const docxPath = join(scratch, 'multilingual-academic.docx');
        const session = await sessionFixture.restart({
            clean: true,
            hard: true,
            sessionName: () => `e2e-ocr-multilingual-ux-${Date.now()}`,
            extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: docxPath},
        });
        try {
            const {page} = session;
            const sourcePath = await createMultilingualAcademicFixturePdf('ocr-multilingual-academic.pdf');
            await openPdfInApp(page, sourcePath, 90_000);
            await waitForViewerInteractive(page, 90_000);
            await session.command('windowResize', [1440, 900]);

            await clickVisibleButton(page, '#editor-global-toolbar-host', 'OCR');
            await page.waitForSelector('[role="dialog"]', {visible: true});
            await page.waitForSelector('[role="dialog"] [data-language-code="eng"]', {visible: true, timeout: 30_000});

            // Initially 1 language (English) is selected as Primary and the multi-language note is hidden.
            expect(
                await page.$eval('[role="dialog"] [data-language-code="eng"]', (chip) => ({
                    primary: chip.getAttribute('data-primary'),
                    badge: chip.querySelector('.chip-primary-badge')?.textContent?.trim() ?? null,
                })),
            ).toEqual({primary: 'true', badge: 'Primary'});
            expect(await page.$('[role="dialog"] .language-multilingual-note')).toBeNull();

            // Select Hebrew, Ancient Greek, and Russian (4 languages total) and verify real DOM focus follows selection.
            await toggleOcrLanguageChip(page, 'heb', true);
            await expectFocusedOcrLanguageChip(page, 'heb');
            await toggleOcrLanguageChip(page, 'grc', true);
            await toggleOcrLanguageChip(page, 'rus', true);
            await expectFocusedOcrLanguageChip(page, 'rus');

            // Non-blocking note appears, counter reads 4 of 4, and a 5th unselected chip is disabled.
            await page.waitForSelector('[role="dialog"] .language-multilingual-note[role="note"]', {visible: true});
            const pickerStateAtCap = await page.$eval('[role="dialog"]', (dialog) => ({
                count: dialog.querySelector('.language-selection-count')?.textContent?.trim() ?? '',
                note: dialog.querySelector('.language-multilingual-note')?.textContent?.trim() ?? '',
                deuDisabled: dialog.querySelector<HTMLButtonElement>('[data-language-code="deu"] [role="checkbox"]')?.disabled ?? false,
                selectedCodes: Array.from(dialog.querySelectorAll('[data-slot="item"].is-selected')).map((item) =>
                    item.getAttribute('data-language-code'),
                ),
            }));
            expect(pickerStateAtCap.count).toBe('4 of 4');
            expect(pickerStateAtCap.note).toContain('primary language');
            expect(pickerStateAtCap.note).toContain('writing system');
            expect(pickerStateAtCap.deuDisabled).toBe(true);
            expect(pickerStateAtCap.selectedCodes).toEqual(['eng', 'heb', 'grc', 'rus']);
            await expectOcrLanguageChipsWithinBounds(page);

            // One-click promote Hebrew to Primary, then promote English back to Primary (preserving remaining order and focus).
            await promoteOcrLanguageChip(page, 'heb');
            await expectFocusedOcrLanguageChip(page, 'heb');
            expect(
                await page.$$eval('[role="dialog"] [data-slot="item"].is-selected', (items) =>
                    items.map((item) => ({
                        code: item.getAttribute('data-language-code'),
                        primary: item.getAttribute('data-primary') === 'true',
                    })),
                ),
            ).toEqual([
                {code: 'heb', primary: true},
                {code: 'eng', primary: false},
                {code: 'grc', primary: false},
                {code: 'rus', primary: false},
            ]);
            await expectOcrLanguageChipsWithinBounds(page);
            await promoteOcrLanguageChip(page, 'eng');
            await expectFocusedOcrLanguageChip(page, 'eng');
            expect(
                await page.$$eval('[role="dialog"] [data-slot="item"].is-selected', (items) =>
                    items.map((item) => item.getAttribute('data-language-code')),
                ),
            ).toEqual(['eng', 'heb', 'grc', 'rus']);

            await clickVisibleButton(page, '[role="dialog"]', ['Start OCR', 'Download and start OCR']);
            await waitForFunctionInPage(
                page,
                () => document.querySelector('[role="dialog"]')?.textContent?.includes('OCR complete - PDF is now searchable') === true,
                {timeout: OCR_TIMEOUT_MS},
            );
            await clickVisibleButton(page, '[role="dialog"]', 'Close');
            await page.waitForSelector('[role="dialog"]', {hidden: true});
            await waitForViewerInteractive(page, 90_000);

            // Verify rendered .text-layer contains recognized words across all 4 scripts.
            await waitForFunctionInPage(
                page,
                (host: string) =>
                    (document.querySelector(`${host} .page_container[data-page="1"] .text-layer[data-pdf-text-layer-ready="true"]`)
                        ?.textContent?.length ?? 0) > 40,
                {timeout: 30_000},
                ACTIVE_HOST,
            );
            const textLayerContent = await page.$eval(
                `${ACTIVE_HOST} .page_container[data-page="1"] .text-layer`,
                (layer) => layer.textContent ?? '',
            );
            const stripMarks = (value: string) => value.normalize('NFD').replace(/\p{M}+/gu, '');
            const strippedLayer = stripMarks(textLayerContent);
            expect(strippedLayer).toContain('Philology');
            // PDF.js splits pointed RTL words into per-glyph spans in `.text-layer`, so collapse
            // inter-glyph spaces when inspecting the raw text layer while still asserting niqqud marks.
            expect(strippedLayer.replace(/\s+/gu, '')).toContain('והטהרה');
            expect(strippedLayer).toContain('λογος');
            expect(strippedLayer).toContain('Москва');
            // Confirm pointed Hebrew (niqqud) and polytonic Greek diacritics were recognized
            // so unpointed/accent-free queries prove true diacritic-insensitive matching.
            expect(textLayerContent).toMatch(/[\u0591-\u05C7]/u);
            expect(textLayerContent.normalize('NFC')).toContain('λόγος'.normalize('NFC'));

            // Verify in-app search including diacritic-insensitive search on pointed Hebrew and polytonic Greek.
            await openDocumentSidebarTab(page, 'Search');
            const searchInputSelector = `${ACTIVE_HOST} .document-search-bar input`;
            const searchChecks = [
                {query: 'והטהרה', expectedMarkedForm: 'וְהַטְהֶרֶה'},
                {query: 'λογος', expectedMarkedForm: 'λόγος'},
                {query: 'Москва', expectedMarkedForm: 'Москва'},
            ] as const;
            for (const {query, expectedMarkedForm} of searchChecks) {
                await clickAsUser(page, searchInputSelector);
                await page.$eval(searchInputSelector, (input) => {
                    (input as HTMLInputElement).select();
                });
                await page.keyboard.press('Backspace');
                await page.keyboard.type(query);
                await page.keyboard.press('Enter');
                const normalizedQuery = stripMarks(query).toLocaleLowerCase();
                await waitForFunctionInPage(
                    page,
                    (host: string, rawQuery: string, expectedNormalized: string) => {
                        const panel = document.querySelector(`${host} .document-search-results`);
                        if (!panel || panel.querySelector('.document-search-results-spinner') !== null) {
                            return false;
                        }
                        const summary = panel.querySelector('.document-search-results-header-summary')?.textContent ?? '';
                        if (!summary.includes(rawQuery)) {
                            return false;
                        }
                        const marks = Array.from(
                            panel.querySelectorAll<HTMLElement>('.document-search-result .document-search-result-highlight'),
                        );
                        return marks.some(
                            (mark) =>
                                (mark.textContent ?? '')
                                    .normalize('NFD')
                                    .replace(/\p{M}+/gu, '')
                                    .toLocaleLowerCase() === expectedNormalized,
                        );
                    },
                    {timeout: 30_000},
                    ACTIVE_HOST,
                    query,
                    normalizedQuery,
                );
                const firstResult = await page.$eval(`${ACTIVE_HOST} .document-search-result`, (row) => ({
                    highlight: row.querySelector('.document-search-result-highlight')?.textContent ?? '',
                    snippet: row.querySelector('.document-search-result-snippet')?.textContent ?? '',
                }));
                expect(stripMarks(firstResult.highlight).toLocaleLowerCase()).toBe(normalizedQuery);
                expect(firstResult.highlight.normalize('NFC')).toBe(expectedMarkedForm.normalize('NFC'));
                expect(firstResult.snippet.normalize('NFC')).toContain(expectedMarkedForm.normalize('NFC'));

                await clickAsUser(page, `${ACTIVE_HOST} .document-search-result`);
                await waitForFunctionInPage(
                    page,
                    (host: string, expectedNormalized: string) => {
                        const activeRow = document.querySelector(`${host} .document-search-result.is-active`);
                        const activeHighlight = activeRow?.querySelector('.document-search-result-highlight')?.textContent ?? '';
                        const normalizedActive = activeHighlight
                            .normalize('NFD')
                            .replace(/\p{M}+/gu, '')
                            .toLocaleLowerCase();
                        const pageHighlight = document.querySelector<HTMLElement>(`${host} .pdf-search-highlight--current`);
                        return normalizedActive === expectedNormalized && pageHighlight !== null && pageHighlight.checkVisibility();
                    },
                    {timeout: 15_000},
                    ACTIVE_HOST,
                    normalizedQuery,
                );
            }

            // Export DOCX and verify the exported document contains recognized multilingual text across all 4 scripts.
            await waitForFunctionInPage(
                page,
                () => {
                    const toolbar = (
                        window as Window & {
                            __evbTestApi?: {
                                getActiveToolbarSnapshot?: () => {
                                    canExportDocx: boolean;
                                    isAnySaving: boolean;
                                    isHistoryBusy: boolean;
                                } | null;
                            };
                        }
                    ).__evbTestApi?.getActiveToolbarSnapshot?.();
                    return toolbar?.canExportDocx === true && !toolbar.isAnySaving && !toolbar.isHistoryBusy;
                },
                {timeout: 60_000},
            );
            await activateMenuItemAsUser(page, {accelerator: 'CmdOrCtrl+Shift+E'});
            await waitForFunctionInPage(page, () => document.body.innerText.includes('DOCX saved'), {timeout: 60_000});
            expect(existsSync(docxPath)).toBe(true);

            const docxText = stripMarks(extractDocxPlainText(await readDocxDocumentXml(docxPath)));
            expect(docxText).toContain('Philology');
            expect(docxText).toContain('והטהרה');
            expect(docxText).toContain('λογος');
            expect(docxText).toContain('Москва');
        } finally {
            await sessionFixture.restart({clean: true, hard: true});
            await rm(scratch, {recursive: true, force: true});
        }
    });
});
