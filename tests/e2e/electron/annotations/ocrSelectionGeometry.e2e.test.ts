import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { GlobalFonts, createCanvas } from '@napi-rs/canvas';
import { PDFDocument } from 'pdf-lib';
import type { ElementHandle, Page } from 'puppeteer-core';
import { describe, expect, it } from 'vitest';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { createFixturePath } from '@tests/e2e/electron/helpers/fixtures';
import { evaluateInPage, waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { clickAsUser } from '@tests/e2e/electron/helpers/userInput';
import { openPdfInApp, waitForViewerInteractive } from '@tests/e2e/electron/helpers/viewerCore';

GlobalFonts.registerFromPath(join(process.cwd(), 'scripts/fixtures/ocr-language-fonts/NotoSans-Regular.ttf'), 'EvbOcrGeometrySans');

const ACTIVE_HOST = '.workspace-host[data-workspace-active="true"]';
const OCR_TIMEOUT_MS = 120_000;
const CANVAS_WIDTH = 1224;
const CANVAS_HEIGHT = 800;

interface INormalizedRect {
    left: number;
    top: number;
    right: number;
    bottom: number;
}

interface IWordFixtureBox {
    word: string;
    normalizedInkRect: INormalizedRect;
}

interface IClientRect {
    left: number;
    top: number;
    right: number;
    bottom: number;
    width: number;
    height: number;
}

/**
 * Draws a clean two-line scanned page with bundled NotoSans and measures the
 * exact pixel ink bounding box of each target word directly from the raster.
 */
async function createOcrSelectionGeometryFixturePdf(filename: string) {
    const canvas = createCanvas(CANVAS_WIDTH, CANVAS_HEIGHT);
    const context = canvas.getContext('2d');
    context.fillStyle = '#ffffff';
    context.fillRect(0, 0, CANVAS_WIDTH, CANVAS_HEIGHT);
    context.fillStyle = '#111111';
    context.font = '56px EvbOcrGeometrySans';

    const lines = [
        { prefix: 'Harbor ', target: 'lantern', suffix: ' signal', baselineY: 240 },
        { prefix: 'Copper ', target: 'compass', suffix: ' voyage', baselineY: 460 },
    ] as const;

    const words: IWordFixtureBox[] = [];
    for (const line of lines) {
        const startX = 90;
        const fullText = `${line.prefix}${line.target}${line.suffix}`;
        context.fillText(fullText, startX, line.baselineY);

        const prefixWidth = context.measureText(line.prefix).width;
        const targetWidth = context.measureText(line.target).width;
        const searchLeft = Math.max(0, Math.floor(startX + prefixWidth - 4));
        const searchRight = Math.min(CANVAS_WIDTH - 1, Math.ceil(startX + prefixWidth + targetWidth + 4));
        const searchTop = Math.max(0, line.baselineY - 72);
        const searchBottom = Math.min(CANVAS_HEIGHT - 1, line.baselineY + 32);

        const pixels = context.getImageData(searchLeft, searchTop, searchRight - searchLeft + 1, searchBottom - searchTop + 1).data;
        const regionWidth = searchRight - searchLeft + 1;
        const regionHeight = searchBottom - searchTop + 1;

        let minX = regionWidth;
        let maxX = -1;
        let minY = regionHeight;
        let maxY = -1;
        for (let y = 0; y < regionHeight; y += 1) {
            for (let x = 0; x < regionWidth; x += 1) {
                const offset = (y * regionWidth + x) * 4;
                const luma = pixels[offset]! * 77 + pixels[offset + 1]! * 150 + pixels[offset + 2]! * 29;
                if (luma < 200 * 256) {
                    if (x < minX) {
                        minX = x;
                    }
                    if (x > maxX) {
                        maxX = x;
                    }
                    if (y < minY) {
                        minY = y;
                    }
                    if (y > maxY) {
                        maxY = y;
                    }
                }
            }
        }
        if (maxX < minX || maxY < minY) {
            throw new Error(`Failed to measure raster ink bounds for "${line.target}"`);
        }

        words.push({
            word: line.target,
            normalizedInkRect: {
                left: (searchLeft + minX) / CANVAS_WIDTH,
                top: (searchTop + minY) / CANVAS_HEIGHT,
                right: (searchLeft + maxX + 1) / CANVAS_WIDTH,
                bottom: (searchTop + maxY + 1) / CANVAS_HEIGHT,
            },
        });
    }

    const doc = await PDFDocument.create();
    const image = await doc.embedPng(canvas.toBuffer('image/png'));
    doc.addPage([CANVAS_WIDTH / 2, CANVAS_HEIGHT / 2]).drawImage(image, {
        x: 0,
        y: 0,
        width: CANVAS_WIDTH / 2,
        height: CANVAS_HEIGHT / 2,
    });

    const filePath = createFixturePath(filename);
    await writeFile(filePath, await doc.save());
    return { filePath, words };
}

async function clickVisibleButton(page: Page, scope: string, label: string, timeoutMs = 30_000) {
    const handle = await page.waitForFunction(
        (selector: string, expected: string) =>
            Array.from(document.querySelectorAll<HTMLButtonElement>(`${selector} button`)).find(
                (button) =>
                    (button.getAttribute('aria-label') ?? button.textContent ?? '').trim() === expected &&
                    !button.disabled &&
                    button.checkVisibility(),
            ),
        { timeout: timeoutMs },
        scope,
        label,
    );
    await clickAsUser(page, handle.asElement() as ElementHandle<HTMLButtonElement>);
}

async function runOcrOnCurrentDocument(page: Page) {
    const directOcrButton = await page.evaluateHandle(() =>
        Array.from(document.querySelectorAll<HTMLButtonElement>('#editor-global-toolbar-host button')).find(
            (button) =>
                (button.getAttribute('aria-label') ?? button.textContent ?? '').trim() === 'OCR' &&
                !button.disabled &&
                button.checkVisibility(),
        ),
    );
    const directElement = directOcrButton.asElement() as ElementHandle<HTMLButtonElement> | null;
    if (directElement) {
        await clickAsUser(page, directElement);
    } else {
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
            { timeout: 30_000 },
        );
        await clickAsUser(page, ocrItem.asElement() as ElementHandle<HTMLElement>);
    }
    await page.waitForSelector('[role="dialog"]', { visible: true, timeout: 15_000 });
    await clickVisibleButton(page, '[role="dialog"]', 'Start OCR');
    await page.waitForSelector('[role="dialog"]', { hidden: true, timeout: 15_000 });
    await waitForFunctionInPage(
        page,
        () =>
            document.querySelector('.document-activity-row[data-activity-kind="ocr"]') === null &&
            document.body.innerText.includes('OCR complete - PDF is now searchable'),
        { timeout: OCR_TIMEOUT_MS },
    );
    await waitForViewerInteractive(page, 90_000);
}

async function dragSelectWithMouse(page: Page, start: { x: number; y: number }, end: { x: number; y: number }) {
    const cdp = await page.createCDPSession();
    try {
        await cdp.send('Input.dispatchMouseEvent', {
            type: 'mouseMoved',
            x: start.x,
            y: start.y,
            button: 'none',
            buttons: 0,
        });
        await cdp.send('Input.dispatchMouseEvent', {
            type: 'mousePressed',
            x: start.x,
            y: start.y,
            button: 'left',
            buttons: 1,
            clickCount: 1,
        });
        const steps = 16;
        for (let step = 1; step <= steps; step += 1) {
            await cdp.send('Input.dispatchMouseEvent', {
                type: 'mouseMoved',
                x: start.x + ((end.x - start.x) * step) / steps,
                y: start.y + ((end.y - start.y) * step) / steps,
                button: 'left',
                buttons: 1,
            });
        }
        await cdp.send('Input.dispatchMouseEvent', {
            type: 'mouseReleased',
            x: end.x,
            y: end.y,
            button: 'left',
            buttons: 0,
            clickCount: 1,
        });
    } finally {
        await cdp.detach();
    }
}

function measureRectOverlap(a: IClientRect, b: IClientRect) {
    const interLeft = Math.max(a.left, b.left);
    const interTop = Math.max(a.top, b.top);
    const interRight = Math.min(a.right, b.right);
    const interBottom = Math.min(a.bottom, b.bottom);
    const interWidth = Math.max(0, interRight - interLeft);
    const interHeight = Math.max(0, interBottom - interTop);
    const interArea = interWidth * interHeight;
    const areaA = Math.max(0, a.width) * Math.max(0, a.height);
    const areaB = Math.max(0, b.width) * Math.max(0, b.height);
    const unionArea = areaA + areaB - interArea;
    return {
        horizontalCoverage: b.width > 0 ? interWidth / b.width : 0,
        verticalCoverage: b.height > 0 ? interHeight / b.height : 0,
        iou: unionArea > 0 ? interArea / unionArea : 0,
        centerDeltaX: Math.abs((a.left + a.right) / 2 - (b.left + b.right) / 2),
        centerDeltaY: Math.abs((a.top + a.bottom) / 2 - (b.top + b.bottom) / 2),
    };
}

describe('Electron E2E - OCR selection geometry (AP-17c)', () => {
    const sessionFixture = createElectronE2ESessionFixture({
        sessionName: () => `e2e-ocr-selection-geometry-${Date.now()}`,
        restartBeforeEach: false,
    });

    it('drag-selects OCR words with real mouse input and aligns the DOM selection rect with rendered glyph ink', async () => {
        const session = sessionFixture.getSession();
        const { page } = session;
        await session.command('windowResize', [1280, 900]);

        const { filePath, words } = await createOcrSelectionGeometryFixturePdf('ocr-selection-geometry-witness.pdf');
        await openPdfInApp(page, filePath, 90_000);
        await waitForViewerInteractive(page, 90_000);
        await runOcrOnCurrentDocument(page);

        await waitForFunctionInPage(
            page,
            (host: string, expectedWords: string[]) => {
                const text =
                    document
                        .querySelector(`${host} .page_container[data-page="1"] .text-layer[data-pdf-text-layer-ready="true"]`)
                        ?.textContent?.toLocaleLowerCase() ?? '';
                return expectedWords.every((word) => text.includes(word));
            },
            { timeout: 30_000 },
            ACTIVE_HOST,
            words.map((entry) => entry.word),
        );

        const canvasBounds = await evaluateInPage(
            page,
            (host: string) => {
                const canvas = document.querySelector<HTMLCanvasElement>(`${host} .page_container[data-page="1"] .page_canvas canvas`);
                if (!canvas) {
                    return null;
                }
                const rect = canvas.getBoundingClientRect();
                return {
                    left: rect.left,
                    top: rect.top,
                    width: rect.width,
                    height: rect.height,
                };
            },
            ACTIVE_HOST,
        );
        expect(canvasBounds).not.toBeNull();

        for (const entry of words) {
            // Clear any prior selection before starting the drag.
            await evaluateInPage(page, () => {
                window.getSelection()?.removeAllRanges();
            });

            const inkRect: IClientRect = {
                left: canvasBounds!.left + entry.normalizedInkRect.left * canvasBounds!.width,
                top: canvasBounds!.top + entry.normalizedInkRect.top * canvasBounds!.height,
                right: canvasBounds!.left + entry.normalizedInkRect.right * canvasBounds!.width,
                bottom: canvasBounds!.top + entry.normalizedInkRect.bottom * canvasBounds!.height,
                width: (entry.normalizedInkRect.right - entry.normalizedInkRect.left) * canvasBounds!.width,
                height: (entry.normalizedInkRect.bottom - entry.normalizedInkRect.top) * canvasBounds!.height,
            };

            // Chromium preserves fractional CDP coordinates for pointerdown but truncates
            // mousedown. Keep both on the same side of the caret in a gap between words.
            const midY = Math.round((inkRect.top + inkRect.bottom) / 2);
            const leadInPx = Math.max(4, Math.min(8, inkRect.height * 0.2));
            await dragSelectWithMouse(
                page,
                { x: Math.round(inkRect.left - leadInPx), y: midY },
                { x: Math.round(inkRect.right + leadInPx), y: midY },
            );

            const selectionResult = await evaluateInPage(page, () => {
                const selection = window.getSelection();
                if (!selection || selection.rangeCount === 0) {
                    return null;
                }
                const range = selection.getRangeAt(0);
                const rect = range.getBoundingClientRect();
                return {
                    text: selection.toString().trim(),
                    rect: {
                        left: rect.left,
                        top: rect.top,
                        right: rect.right,
                        bottom: rect.bottom,
                        width: rect.width,
                        height: rect.height,
                    },
                };
            });

            expect(selectionResult, `expected non-empty selection for "${entry.word}"`).not.toBeNull();
            expect(selectionResult!.text).toBe(entry.word);

            const overlap = measureRectOverlap(selectionResult!.rect, inkRect);
            const detail = JSON.stringify({
                word: entry.word,
                inkRect,
                selectionRect: selectionResult!.rect,
                overlap,
            });
            expect(overlap.horizontalCoverage, `horizontal alignment failed: ${detail}`).toBeGreaterThanOrEqual(0.75);
            expect(overlap.verticalCoverage, `vertical alignment failed: ${detail}`).toBeGreaterThanOrEqual(0.6);
            expect(overlap.iou, `selection-to-ink IoU too low: ${detail}`).toBeGreaterThanOrEqual(0.45);
            expect(overlap.centerDeltaX, `horizontal center drift too large: ${detail}`).toBeLessThanOrEqual(
                Math.max(8, inkRect.width * 0.2),
            );
            expect(overlap.centerDeltaY, `vertical center drift too large: ${detail}`).toBeLessThanOrEqual(
                Math.max(8, inkRect.height * 0.35),
            );
        }
    });
});
