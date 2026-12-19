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

    it('starts sharp post-pinch rasterization immediately on touch release without waiting for wheel grace timers', async () => {
        const pdf = await PDFDocument.create();
        for (let index = 0; index < 2; index += 1) {
            const sheet = pdf.addPage([280, 420]);
            for (let y = 40; y < 380; y += 20) {
                sheet.drawRectangle({ x: 24, y, width: 232, height: 1.5, color: rgb(0, 0, 0) });
            }
        }
        const page = await lifecycle.browser.newPage({
            hasTouch: true,
            isMobile: true,
            viewport: { width: 390, height: 668 },
            deviceScaleFactor: 1,
        });
        try {
            // Hold >= 100 ms timers only when armed so the test proves deterministically
            // that touch release does not wait behind the 180 ms wheel-zoom grace timer.
            await page.addInitScript(() => {
                const nativeSetTimeout = window.setTimeout.bind(window);
                const nativeClearTimeout = window.clearTimeout.bind(window);
                let holdingLongTimers = false;
                let nextHeldId = 1_000_000;
                const heldTimers = new Map<number, () => void>();
                window.setTimeout = ((handler: TimerHandler, timeout?: number, ...args: unknown[]) => {
                    if (holdingLongTimers && typeof timeout === 'number' && timeout >= 100) {
                        const id = nextHeldId++;
                        heldTimers.set(id, () => {
                            if (typeof handler === 'function') {
                                handler(...args);
                            }
                        });
                        return id;
                    }
                    return nativeSetTimeout(handler, timeout, ...args);
                }) as typeof window.setTimeout;
                window.clearTimeout = ((id?: number) => {
                    if (typeof id === 'number' && heldTimers.delete(id)) {
                        return;
                    }
                    nativeClearTimeout(id);
                }) as typeof window.clearTimeout;
                Reflect.set(window, '__longTimerHold', {
                    arm() {
                        holdingLongTimers = true;
                    },
                    release() {
                        holdingLongTimers = false;
                        const callbacks = [...heldTimers.values()];
                        heldTimers.clear();
                        for (const callback of callbacks) {
                            callback();
                        }
                    },
                    count() {
                        return heldTimers.size;
                    },
                });
            });
            await openPdfFromChooser(page, {
                name: 'pinch-release.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(await pdf.save()),
            });
            await settleActiveOpen(page);
            const viewport = page.locator('[data-document-viewer-chassis-viewport]');
            await viewport.evaluate((element) => {
                const first = element.querySelector('.page_container[data-page="1"]')!.getBoundingClientRect();
                const box = element.getBoundingClientRect();
                element.scrollTop += first.bottom - (box.top + box.height / 2 - 10);
            });
            const page1 = viewport.locator('.page_container--rendered[data-page="1"]');
            const page2 = viewport.locator('.page_container--rendered[data-page="2"]');
            await Promise.all([page1.locator('canvas').first().waitFor(), page2.locator('canvas').first().waitFor()]);

            const readMetrics = () =>
                viewport.evaluate((element: HTMLElement) => {
                    const p1 = element.querySelector<HTMLElement>('.page_container[data-page="1"]')!;
                    const p2 = element.querySelector<HTMLElement>('.page_container[data-page="2"]')!;
                    const r1 = p1.getBoundingClientRect();
                    const r2 = p2.getBoundingClientRect();
                    const p2Render = p2.querySelector<HTMLCanvasElement>('.page_canvas__render-layer canvas');
                    const p2Detail = p2.querySelector<HTMLCanvasElement>('.page_canvas__detail-layer canvas');
                    return {
                        gap: r2.top - r1.bottom,
                        p1Width: r1.width,
                        p2Top: r2.top,
                        p2Width: r2.width,
                        p2LayoutWidth: p2.offsetWidth,
                        p2Raster: p2.getAttribute('data-page-raster'),
                        p2RenderWidth: p2Render?.width ?? 0,
                        p2DetailWidth: p2Detail?.width ?? 0,
                    };
                });

            const initial = await readMetrics();
            expect(initial.gap).toBeCloseTo(20, 0);
            expect(initial.p2RenderWidth).toBeGreaterThan(0);

            const cdp = await page.context().newCDPSession(page);
            const x = 195;
            const y = Math.round(initial.p2Top - initial.gap / 2);
            for (const [step, radius] of [48, 64, 80, 96, 110].entries()) {
                await cdp.send('Input.dispatchTouchEvent', {
                    type: step === 0 ? 'touchStart' : 'touchMove',
                    touchPoints: [
                        { x: x - radius, y, id: 1 },
                        { x: x + radius, y, id: 2 },
                    ],
                });
            }
            await waitForAnimationFrames(page, 2);
            const held = await readMetrics();
            expect(held.p2Width / initial.p2Width).toBeGreaterThan(1.8);
            expect(Math.abs(held.gap - initial.gap)).toBeLessThan(1);
            expect(held.p2LayoutWidth).toBe(initial.p2LayoutWidth);
            expect(held.p2RenderWidth).toBe(initial.p2RenderWidth);

            // Arm the long-timer hold before lifting fingers so any 180 ms grace timer cannot fire.
            await page.evaluate(() => (Reflect.get(window, '__longTimerHold') as { arm(): void }).arm());
            await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });

            await expect
                .poll(
                    async () => {
                        const current = await readMetrics();
                        const hasSharpSurface = current.p2RenderWidth >= Math.floor(current.p2LayoutWidth) - 1 || current.p2DetailWidth > 0;
                        return current.p2LayoutWidth > initial.p2LayoutWidth && current.p2Raster === 'current' && hasSharpSurface;
                    },
                    { timeout: 15_000 },
                )
                .toBe(true);

            const settled = await readMetrics();
            expect(Math.abs(settled.gap - initial.gap)).toBeLessThan(1);
            expect(Math.abs(settled.p2Top - held.p2Top)).toBeLessThan(2);
            expect(Math.abs(settled.p2Width - held.p2Width)).toBeLessThan(2);
        } finally {
            await page
                .evaluate(() => (Reflect.get(window, '__longTimerHold') as { release(): void } | undefined)?.release())
                .catch(() => {});
            await page.close();
        }
    });
});
