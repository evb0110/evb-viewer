import { copyFile, mkdir, mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { PDFArray, PDFDict, PDFDocument, PDFName, PDFNumber, PDFRef } from 'pdf-lib';
import { describe, expect, it, onTestFinished } from 'vitest';
import type { Page } from 'puppeteer-core';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {
    openPdfInApp,
    waitForPdfLoaded,
    waitForViewerInteractive,
    openAnnotationsTab,
    saveViaVisibleToolbar,
} from '@tests/e2e/electron/helpers/viewerCore';
import { activateMenuItemAsUser, clickAsUser } from '@tests/e2e/electron/helpers/userInput';
import { waitForViewportQuiet } from '@tests/e2e/electron/helpers/viewportPageObservation';
import { createCanonicalTextBoxWithPointer } from '@tests/e2e/electron/helpers/viewerAnnotations';

async function lineDragPoints(page: Page, text: string) {
    return page.evaluate((expected: string) => {
        const spans = Array.from(
            document.querySelectorAll<HTMLElement>('.editor-pane.is-active .textLayer span, .editor-pane.is-active .text-layer span'),
        );
        const span = spans.find((candidate) => candidate.textContent?.includes(expected));
        const node = span?.firstChild;
        if (!(node instanceof Text)) {
            throw new Error(`Rendered PDF text was unavailable: ${expected}`);
        }
        const start = node.textContent!.indexOf(expected);
        const range = document.createRange();
        range.setStart(node, start);
        range.setEnd(node, start + 1);
        const first = range.getBoundingClientRect();
        range.setStart(node, start + expected.length - 1);
        range.setEnd(node, start + expected.length);
        const last = range.getBoundingClientRect();
        return {
            start: {
                x: first.left + 0.25,
                y: first.top + first.height / 2,
            },
            end: {
                x: last.right - 0.25,
                y: last.top + last.height / 2,
            },
        };
    }, text);
}

/** Cmd+C reaches the app menu only through the OS, so macOS presses the menu item. */
async function pressCopy(page: Page) {
    if (process.platform === 'darwin') {
        await activateMenuItemAsUser(page, { accelerator: 'CmdOrCtrl+C' });
    } else {
        await page.keyboard.down('Control');
        await page.keyboard.press('C');
        await page.keyboard.up('Control');
    }
}

async function readImportedHighlight(path: string) {
    const bytes = await readFile(path);
    const pdf = await PDFDocument.load(bytes);
    const refs = pdf.getPage(0).node.lookup(PDFName.of('Annots'), PDFArray).asArray();
    const ref = refs.find((value) => pdf.context.lookup(value, PDFDict).get(PDFName.of('Subtype'))?.toString() === '/Highlight');
    if (!(ref instanceof PDFRef)) {
        throw new Error('The fixture has no referenced highlight');
    }
    const dictionary = pdf.context.lookup(ref, PDFDict);
    const objectBytes = [
        ...bytes.toString('latin1').matchAll(new RegExp(`${ref.objectNumber} ${ref.generationNumber} obj[\\s\\S]*?endobj`, 'gu')),
    ].at(-1)?.[0];
    if (!objectBytes) {
        throw new Error('The highlight object bytes are missing');
    }
    return {
        dictionary: dictionary.toString(),
        objectBytes,
        rect: dictionary
            .lookup(PDFName.of('Rect'), PDFArray)
            .asArray()
            .map((value) => pdf.context.lookup(value, PDFNumber).asNumber()),
        flags: dictionary.lookup(PDFName.of('F'), PDFNumber).asNumber(),
    };
}

async function importedHighlightRegion(page: Page) {
    return page.$eval('.editor-pane.is-active .page_container[data-page="1"] canvas', (element) => {
        const rect = element.getBoundingClientRect();
        return {
            x: rect.left + (rect.width * 80) / 612,
            y: rect.top + (rect.height * (792 - 585)) / 792,
            width: (rect.width * (360 - 80)) / 612,
            height: (rect.height * (585 - 550)) / 792,
        };
    });
}

async function importedHighlightPixels(page: Page, screenshotPath: string) {
    const region = await importedHighlightRegion(page);
    const bytes = await page.screenshot({ path: screenshotPath });
    return page.evaluate(
        async ({ data, region }) => {
            const image = new Image();
            image.src = `data:image/png;base64,${data}`;
            await image.decode();
            const canvas = new OffscreenCanvas(image.naturalWidth, image.naturalHeight);
            const context = canvas.getContext('2d')!;
            context.drawImage(image, 0, 0);
            const pixels = context.getImageData(
                Math.ceil(region.x),
                Math.ceil(region.y),
                Math.floor(region.width),
                Math.floor(region.height),
            ).data;
            let yellow = 0;
            for (let index = 0; index < pixels.length; index += 4) {
                if (
                    pixels[index]! > 180 &&
                    pixels[index + 1]! > 140 &&
                    pixels[index + 2]! < 160 &&
                    pixels[index]! > pixels[index + 2]! + 60
                ) {
                    yellow += 1;
                }
            }
            return yellow;
        },
        {
            data: Buffer.from(bytes).toString('base64'),
            region,
        },
    );
}

describe('Electron E2E - Text Select over existing highlight', () => {
    const sessions = createElectronE2ESessionFixture({ sessionName: () => `e2e-text-select-highlight-${Date.now()}` });

    it('keeps a Locked highlight unchanged after arrow keys and Save', async () => {
        const { page } = sessions.getSession();
        const directory = await mkdtemp(join(tmpdir(), 'evb-locked-highlight-'));
        onTestFinished(() =>
            rm(directory, {
                recursive: true,
                force: true,
            }),
        );
        const path = join(directory, 'locked.pdf');
        await copyFile(resolve('tests/fixtures/electron/restricted-markup/Highlight-132.pdf'), path);
        const before = await readImportedHighlight(path);
        const artifacts = join('.devkit', 'artifacts', `locked-highlight-${Date.now()}`);
        await mkdir(artifacts, { recursive: true });
        await copyFile(path, join(artifacts, 'input.pdf'));
        await openPdfInApp(page, path);
        await waitForPdfLoaded(page);
        await waitForViewerInteractive(page);
        await openAnnotationsTab(page);
        await clickAsUser(page, '.notes-panel .tool-button[data-tool="select"]');
        await waitForViewportQuiet(page);
        expect(await importedHighlightPixels(page, join(artifacts, 'opened.png'))).toBeGreaterThan(1_000);
        const markup = '.editor-pane.is-active .pdf-annotation-editor-layer [data-annotation-kind="text-markup"]';
        const canonical = await page.$(markup);
        if (canonical) {
            await clickAsUser(page, canonical);
            await page.waitForFunction((selector) => document.querySelector(selector)?.classList.contains('is-selected'), {}, markup);
        } else {
            const region = await importedHighlightRegion(page);
            await page.mouse.click(region.x + region.width / 2, region.y + region.height / 2);
        }
        await page.keyboard.press('ArrowRight');
        await page.keyboard.press('ArrowDown');
        const dirtyAfterArrows = Boolean(await page.$('.tab.is-dirty'));
        await page.screenshot({ path: join(artifacts, 'after-arrows.png') });
        // Force a real incremental Save even when the restricted mark stayed untouched.
        await createCanonicalTextBoxWithPointer(page, 'Unrelated save beside Locked', {
            x: 0.2,
            y: 0.65,
        });
        await saveViaVisibleToolbar(page, 30_000, path);
        const saved = await readImportedHighlight(path);
        await copyFile(path, join(artifacts, 'saved.pdf'));
        await page.screenshot({ path: join(artifacts, 'saved.png') });
        console.log('LOCKED_HIGHLIGHT', {
            before,
            saved,
            dirtyAfterArrows,
            artifacts,
        });
        expect(saved.rect).toEqual([80, 550, 360, 585]);
        expect(saved.flags).toBe(132);
        expect(saved).toEqual(before);
        expect(dirtyAfterArrows, 'arrow keys cannot edit a foreign Locked highlight').toBe(false);
        expect(await page.$$(markup)).toHaveLength(0);
    });

    it('copies Hello after a CDP word drag through stacked highlights', async () => {
        const { page } = sessions.getSession();
        await openPdfInApp(page, resolve('tests/fixtures/electron/generated-text.pdf'));
        await waitForPdfLoaded(page);
        await waitForViewerInteractive(page);
        await page.waitForSelector('.page_container[data-page="1"] [data-annotation-hit-target]');
        const points = await lineDragPoints(page, 'Hello');
        const stackedTargets = await page.evaluate(
            ({ x, y }) => document.elementsFromPoint(x, y).filter((element) => element.hasAttribute('data-annotation-hit-target')).length,
            points.start,
        );
        expect(stackedTargets).toBeGreaterThan(1);
        await page.evaluate(() => navigator.clipboard.writeText('selection-sentinel'));
        const cdp = await page.createCDPSession();
        try {
            await cdp.send('Input.dispatchMouseEvent', {
                type: 'mouseMoved',
                ...points.start,
                button: 'none',
                buttons: 0,
            });
            await cdp.send('Input.dispatchMouseEvent', {
                type: 'mousePressed',
                ...points.start,
                button: 'left',
                buttons: 1,
                clickCount: 1,
            });
            for (let step = 1; step <= 12; step += 1) {
                await cdp.send('Input.dispatchMouseEvent', {
                    type: 'mouseMoved',
                    x: points.start.x + ((points.end.x - points.start.x) * step) / 12,
                    y: points.start.y,
                    button: 'left',
                    buttons: 1,
                });
            }
            await cdp.send('Input.dispatchMouseEvent', {
                type: 'mouseReleased',
                ...points.end,
                button: 'left',
                buttons: 0,
                clickCount: 1,
            });
        } finally {
            await cdp.detach();
        }
        const selected = await page.evaluate(() => document.getSelection()?.toString() ?? '');
        await pressCopy(page);
        await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe('Hello');
        const copied = await page.evaluate(() => navigator.clipboard.readText());
        console.log(
            `STACKED_HIGHLIGHT_SELECTION ${JSON.stringify({
                stackedTargets,
                selected,
                copied,
            })}`,
        );
        expect(selected).toBe('Hello');
        expect(copied).toBe('Hello');
    });
});
