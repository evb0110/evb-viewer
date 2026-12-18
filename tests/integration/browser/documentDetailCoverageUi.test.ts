import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { PDFDocument, rgb } from 'pdf-lib';
import type { Page } from 'playwright';
import { describe, expect, it } from 'vitest';
import { decodePng } from '@scripts/lib/raster-io-codec.mjs';
import { pixelChanges } from '@scripts/visual-review/compare';
import { lifecycle, openPdfFromChooser, settleActiveOpen, waitForAnimationFrames } from './documentLifecycleTestHelpers';
import { installWorkerReplyHold, noiseJpeg, releaseWorkerReplies, type IWorkerReplyHold } from './workerReplyHold';

const evidenceDir = process.env.EVB_DETAIL_COVERAGE_EVIDENCE_DIR;

// Hairlines blur into gray in the clamped whole-page raster and stay
// black and white in the full-density detail, so a screenshot tells them apart.
async function hairlineSheet(options: { scanAtBottom?: boolean } = {}) {
    const pdf = await PDFDocument.create();
    const sheet = pdf.addPage([420, 14_000]);
    for (let y = 0; y < 14_000; y += 3) {
        sheet.drawRectangle({ x: 0, y, width: 420, height: 0.6, color: rgb(0, 0, 0) });
    }
    if (options.scanAtBottom) {
        // A large scan far below the first view. Each raster density decodes
        // it separately, so the whole-page paint finishes well after the window.
        const jpeg = await noiseJpeg(lifecycle.browser, 4096);
        sheet.drawImage(await pdf.embedJpg(jpeg), { x: 0, y: 0, width: 420, height: 420 });
    }
    return Buffer.from(await pdf.save());
}

function readCoverage(page: Page) {
    return page.locator('#pdf-viewer').evaluate((viewer: HTMLElement) => {
        const box = viewer.getBoundingClientRect();
        const clip = {
            left: box.left + viewer.clientLeft,
            top: box.top + viewer.clientTop,
            right: box.left + viewer.clientLeft + viewer.clientWidth,
            bottom: box.top + viewer.clientTop + viewer.clientHeight,
        };
        const paper = viewer.querySelector('.page_container[data-page="1"]')!.getBoundingClientRect();
        const host = viewer.querySelector<HTMLElement>('.page_container[data-page="1"] .page_canvas__detail-layer')!;
        // Layout boxes, unaffected by the compositor coverage gate on the layer.
        const rects = [...host.querySelectorAll('canvas')].map((canvas) => ({
            left: paper.left + canvas.offsetLeft,
            top: paper.top + canvas.offsetTop,
            right: paper.left + canvas.offsetLeft + canvas.offsetWidth,
            bottom: paper.top + canvas.offsetTop + canvas.offsetHeight,
        }));
        const sharp = {
            left: Math.min(...rects.map((rect) => rect.left)),
            top: Math.min(...rects.map((rect) => rect.top)),
            right: Math.max(...rects.map((rect) => rect.right)),
            bottom: Math.max(...rects.map((rect) => rect.bottom)),
        };
        return {
            left: viewer.scrollLeft,
            top: viewer.scrollTop,
            maxTop: viewer.scrollHeight - viewer.clientHeight,
            // The last scroll offsets at which the sharp rectangle still fills the viewport.
            lastLeft: viewer.scrollLeft + sharp.right - clip.right,
            lastTop: viewer.scrollTop + sharp.bottom - clip.bottom,
            covered:
                rects.length > 0 &&
                host.style.visibility !== 'hidden' &&
                sharp.left <= Math.max(clip.left, paper.left) &&
                sharp.top <= Math.max(clip.top, paper.top) &&
                sharp.right >= Math.min(clip.right, paper.right) &&
                sharp.bottom >= Math.min(clip.bottom, paper.bottom),
        };
    });
}

async function scrollTo(page: Page, offset: { left?: number; top?: number }) {
    await page.locator('#pdf-viewer').evaluate((viewer: HTMLElement, value) => {
        viewer.scrollTo(value);
    }, offset);
    await waitForAnimationFrames(page, 4);
}

async function waitForCoverage(page: Page) {
    await expect.poll(async () => (await readCoverage(page)).covered, { timeout: 15_000 }).toBe(true);
    await waitForAnimationFrames(page, 4);
}

async function shoot(page: Page) {
    const viewer = page.locator('#pdf-viewer');
    const clip = await viewer.evaluate((element: HTMLElement) => {
        const box = element.getBoundingClientRect();
        return {
            x: box.left + element.clientLeft,
            y: box.top + element.clientTop,
            width: element.clientWidth,
            height: element.clientHeight,
        };
    });
    return page.screenshot({ clip, animations: 'allow' });
}

async function withDetailStyle(page: Page, css: string, capture: () => Promise<Buffer>) {
    const style = await page.addStyleTag({ content: `.page_canvas__detail-layer { ${css} }` });
    await waitForAnimationFrames(page, 4);
    try {
        return await capture();
    } finally {
        await style.evaluate((node: HTMLStyleElement) => node.remove());
        await waitForAnimationFrames(page, 4);
    }
}

/** The composited viewport matches the detail with no coverage gate and differs from the base. */
async function expectSharpViewport(page: Page, label: string) {
    const shown = await shoot(page);
    const ungated = await withDetailStyle(page, 'animation: none !important;', () => shoot(page));
    const base = await withDetailStyle(page, 'display: none !important;', () => shoot(page));
    if (evidenceDir) {
        await mkdir(evidenceDir, { recursive: true });
        await writeFile(join(evidenceDir, `${label}.png`), shown);
        await writeFile(join(evidenceDir, `${label}-base.png`), base);
    }
    expect(pixelChanges(ungated, base).pixels, `${label}: detail differs from base`).toBeGreaterThan(10_000);
    expect(pixelChanges(shown, ungated).pixels, `${label}: composited detail`).toBe(0);
}

/** Pixels darker than the clamped base ever paints a hairline. */
function darkPixels(png: Buffer) {
    const { data, channels } = decodePng(png);
    let dark = 0;
    for (let i = 0; i < data.length; i += channels) {
        dark += Number(data[i]! < 96);
    }
    return dark;
}

describe('browser detail raster coverage', () => {
    it('keeps a fully covered viewport sharp at the last covered scroll offset and the document end', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 800, height: 600 }, deviceScaleFactor: 1 });
        try {
            await openPdfFromChooser(page, { name: 'hairlines.pdf', mimeType: 'application/pdf', buffer: await hairlineSheet() });
            await settleActiveOpen(page);
            await waitForCoverage(page);
            await expectSharpViewport(page, 'opened');

            const opened = await readCoverage(page);
            await scrollTo(page, { top: opened.lastTop });
            expect(await readCoverage(page)).toMatchObject({ top: opened.lastTop, covered: true });
            await expectSharpViewport(page, 'last-covered-offset');

            await scrollTo(page, { top: opened.maxTop });
            await waitForCoverage(page);
            await expectSharpViewport(page, 'document-end');

            // A zoomed page scrolls on both axes; scroll offsets are whole pixels.
            await page.locator('#editor-global-toolbar-host button[aria-label^="Zoom In"]:not([disabled])').first().click();
            await waitForCoverage(page);
            const zoomed = await readCoverage(page);
            await scrollTo(page, { left: Math.floor(zoomed.lastLeft) });
            expect((await readCoverage(page)).covered).toBe(true);
            await expectSharpViewport(page, 'zoomed-last-covered-left');
            await scrollTo(page, { top: Math.floor(zoomed.lastTop) });
            expect((await readCoverage(page)).covered).toBe(true);
            await expectSharpViewport(page, 'zoomed-last-covered-top');
        } finally {
            await page.close();
        }
    });

    it('keeps the sharp window when a pan leaves it before the whole page has painted', async () => {
        const page = await lifecycle.browser.newPage({ viewport: { width: 800, height: 600 }, deviceScaleFactor: 1 });
        try {
            let left!: () => void;
            const leftWindow = new Promise<void>((resolve) => (left = resolve));
            await page.exposeFunction('__detailWindowLeft', () => left());
            await installWorkerReplyHold(page);
            await page.addInitScript(() => {
                // Once the first sharp window is on screen, pan one pixel past it.
                new MutationObserver((_, observer) => {
                    const viewer = document.querySelector<HTMLElement>('#pdf-viewer');
                    const paper = viewer?.querySelector<HTMLElement>('.page_container[data-page="1"]');
                    const canvas = paper?.querySelector<HTMLCanvasElement>('.page_canvas__detail-layer > canvas');
                    if (paper?.querySelector('.page_canvas__render-layer canvas')) {
                        observer.disconnect();
                        void Reflect.get(window, '__detailWindowLeft')();
                    } else if (viewer && paper && canvas && !document.querySelector('.document-viewer-chassis__opening-page')) {
                        observer.disconnect();
                        // The opening frame keeps its scroll position for two more frames.
                        requestAnimationFrame(() =>
                            requestAnimationFrame(() => {
                                // Keep the whole-page paint waiting for its scan decode.
                                (Reflect.get(window, '__workerReplyHold') as IWorkerReplyHold).hold();
                                const clipBottom = viewer.getBoundingClientRect().top + viewer.clientTop + viewer.clientHeight;
                                const sharpBottom = paper.getBoundingClientRect().top + canvas.offsetTop + canvas.offsetHeight;
                                viewer.scrollTop += sharpBottom - clipBottom + 1;
                                void Reflect.get(window, '__detailWindowLeft')();
                            }),
                        );
                    }
                }).observe(document, { subtree: true, childList: true });
            });
            await openPdfFromChooser(page, {
                name: 'hairlines-scan.pdf',
                mimeType: 'application/pdf',
                buffer: await hairlineSheet({ scanAtBottom: true }),
            });
            await leftWindow;
            await waitForAnimationFrames(page, 4);
            const shown = await shoot(page);
            const state = await page.evaluate(() => {
                const viewer = document.querySelector<HTMLElement>('#pdf-viewer')!;
                const paper = viewer.querySelector('.page_container[data-page="1"]')!;
                return {
                    base: paper.querySelectorAll('.page_canvas__render-layer canvas').length,
                    detail: paper.querySelectorAll('.page_canvas__detail-layer > canvas').length,
                    uncovered: viewer.scrollTop > 0,
                };
            });
            if (evidenceDir) {
                await mkdir(evidenceDir, { recursive: true });
                await writeFile(join(evidenceDir, 'left-window-before-base.png'), shown);
            }
            expect(state).toEqual({ base: 0, detail: 1, uncovered: true });
            expect(darkPixels(shown)).toBeGreaterThan(20_000);
            await releaseWorkerReplies(page);
            await page.locator('.page_container[data-page="1"] .page_canvas__render-layer canvas').waitFor({ state: 'attached' });
        } finally {
            await page.close();
        }
    });
});
