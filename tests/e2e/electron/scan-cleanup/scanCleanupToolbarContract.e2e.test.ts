import {createCanvas} from '@napi-rs/canvas';
import {PDFDocument} from 'pdf-lib';
import {createHash} from 'node:crypto';
import {existsSync, readFileSync, statSync} from 'node:fs';
import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {describe, expect, it} from 'vitest';
import type {Page} from 'puppeteer-core';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {startElectronE2ESession} from '@tests/e2e/electron/helpers/startElectronE2ESession';
import {activateWorkspaceTab} from '@tests/e2e/electron/helpers/workspaceTabs';
import {clickAsUser, clickFoundAsUser} from '@tests/e2e/electron/helpers/userInput';
import {createLargeScannedFixturePdf, readPdfPageSnapshots} from '@tests/e2e/electron/helpers/fixtures';
import {FIXTURE_SERIF_FONT_FAMILY} from '@tests/e2e/electron/helpers/fixtureFonts';
import {isPdfCanvasInkCoverageSane, renderPdfCanvasFidelityMetrics} from '@tests/helpers/renderPdfCanvasFidelityMetrics';
import {waitForFunctionInPage} from '@tests/e2e/electron/helpers/pageRuntime';
import {installCommittedSurfaceSampler, stopCommittedSurfaceSampler} from '@tests/e2e/electron/helpers/viewerCommittedSurfaceContract';
import {
    clickVisibleToolbarButton,
    openPdfInApp,
    setTabMemoryPolicyForE2E,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import {
    type IWorkspaceExposeProbeWindow,
    readWorkspaceStateValues,
    waitForWorkspaceToolbarIdle,
} from '@tests/e2e/electron/helpers/workspaceExpose';
import {
    SCAN_CLEANUP_RUN_METER_SELECTOR,
    SCAN_CLEANUP_TOOLBAR_CANCEL_DETECTION_SELECTOR,
    SCAN_CLEANUP_TOOLBAR_COUNT_SELECTOR,
    SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR,
} from '@contracts/scan-cleanup/toolbarSelectors';

// The detection meter's painted parts, measured as #967 and #976 failed:
// each glyph box is clipped by every ancestor that clips, and the hit test
// asks what a pointer at a control's centre would reach.
function readDetectionLayout(page: Page) {
    return page.evaluate(
        (toolbarCountSelector: string, cancelDetectionSelector: string) => {
            const cancel = document.querySelector(cancelDetectionSelector)!.getBoundingClientRect();
            const paint = (element: Element | null) => {
                if (!element) {
                    return null;
                }
                const range = document.createRange();
                range.selectNodeContents(element);
                const glyphs = [...range.getClientRects()].filter((rect) => rect.width > 0);
                const ink = glyphs.length > 0 ? glyphs : [element.getBoundingClientRect()];
                const left = Math.min(...ink.map((rect) => rect.left));
                const right = Math.max(...ink.map((rect) => rect.right));
                const top = Math.min(...ink.map((rect) => rect.top));
                const bottom = Math.max(...ink.map((rect) => rect.bottom));
                let shown = {
                    left,
                    right,
                    top,
                    bottom,
                };
                for (let parent = element.parentElement; parent; parent = parent.parentElement) {
                    const style = getComputedStyle(parent);
                    if (style.overflowX === 'visible' && style.overflowY === 'visible') {
                        continue;
                    }
                    const box = parent.getBoundingClientRect();
                    shown = {
                        left: Math.max(shown.left, box.left),
                        right: Math.min(shown.right, box.right),
                        top: Math.max(shown.top, box.top),
                        bottom: Math.min(shown.bottom, box.bottom),
                    };
                }
                return {
                    text: element.textContent?.trim() ?? '',
                    whole:
                        getComputedStyle(element).visibility === 'visible' &&
                        right > left &&
                        shown.left <= left + 0.5 &&
                        shown.right >= right - 0.5 &&
                        shown.top <= top + 0.5 &&
                        shown.bottom >= bottom - 0.5,
                    shownWidth: Math.max(0, shown.right - shown.left),
                    shownArea: Math.max(0, shown.right - shown.left) * Math.max(0, shown.bottom - shown.top),
                    clearOfCancel: right <= cancel.left || left >= cancel.right,
                    rect: {
                        left,
                        right,
                        top,
                        bottom,
                    },
                };
            };
            return {
                phase: paint(document.querySelector('.scan-cleanup-activity-phase')),
                detail: paint(document.querySelector('.scan-cleanup-activity-detail')),
                count: paint(document.querySelector(`${toolbarCountSelector} .scan-cleanup-stable-width-value`)),
                caret: paint(document.querySelector('.scan-cleanup-activity-caret')),
                // Done of the active workspace's toolbar, and what its centre hits.
                done: (() => {
                    const candidates = [
                        ...document.querySelectorAll<HTMLElement>('#editor-global-toolbar-host .scan-cleanup-toolbar-done'),
                    ];
                    const done = candidates[0];
                    const shown = paint(done ?? null);
                    if (!done || !shown) {
                        return null;
                    }
                    const hit = document.elementFromPoint(
                        (shown.rect.left + shown.rect.right) / 2,
                        (shown.rect.top + shown.rect.bottom) / 2,
                    );
                    return {
                        ...shown,
                        candidates: candidates.length,
                        centreHitsDone: Boolean(hit && done.contains(hit)),
                    };
                })(),
                toolbar: document.querySelector('#editor-global-toolbar-host .scan-cleanup-toolbar')?.getBoundingClientRect().toJSON() as
                    DOMRect | undefined,
                row: {
                    height: document.querySelector('.editor-global-toolbar-shell')!.getBoundingClientRect().height,
                    tabStripTop: document.querySelector('.editor-pane.is-active .tab-bar')!.getBoundingClientRect().top,
                },
                host: document.querySelector('#editor-global-toolbar-host')?.getBoundingClientRect().toJSON() as DOMRect | undefined,
                viewerTop: document.querySelector('.workspace-main-shell')?.getBoundingClientRect().top,
                pending:
                    document.querySelector('.scan-cleanup-surface')?.getAttribute('data-detection-status') === 'pending' &&
                    document.querySelector(cancelDetectionSelector) !== null,
                width: window.innerWidth,
                clock: paint(document.querySelector('.scan-cleanup-activity-time .scan-cleanup-stable-width-value')),
                cancel: {
                    left: cancel.left,
                    right: cancel.right,
                    top: cancel.top,
                    bottom: cancel.bottom,
                },
            };
        },
        SCAN_CLEANUP_TOOLBAR_COUNT_SELECTOR,
        SCAN_CLEANUP_TOOLBAR_CANCEL_DETECTION_SELECTOR,
    );
}

// The window's toolbar row and the tab strip under it, which a tab switch
// must leave in place.
function readToolbarRow() {
    return {
        height: document.querySelector('.editor-global-toolbar-shell')!.getBoundingClientRect().height,
        tabStripTop: document.querySelector('.editor-pane.is-active .tab-bar')!.getBoundingClientRect().top,
    };
}

function expectDetectionLayout(layout: Awaited<ReturnType<typeof readDetectionLayout>>, readerRow: ReturnType<typeof readToolbarRow>) {
    // Measured while analysis runs; a finished detection changes the layout.
    expect(layout.pending, JSON.stringify(layout)).toBe(true);
    // One row, as tall as the reader's, so switching tabs leaves the tab
    // strip in place at every width.
    expect(layout.row, JSON.stringify(layout)).toEqual(readerRow);
    // Done stays whole and reachable beside the meter (#976).
    expect(layout.done, JSON.stringify(layout)).toMatchObject({
        candidates: 1,
        whole: true,
        centreHitsDone: true,
    });
    // The toolbar sits wholly in its host, and the document starts below it.
    expect(layout.toolbar!.top, JSON.stringify(layout)).toBeGreaterThanOrEqual(layout.host!.top);
    expect(layout.toolbar!.bottom, JSON.stringify(layout)).toBeLessThanOrEqual(layout.host!.bottom);
    expect(layout.viewerTop!, JSON.stringify(layout)).toBeGreaterThanOrEqual(layout.host!.bottom);
    expect(layout.phase).toMatchObject({
        text: 'Analyze',
        whole: true,
        clearOfCancel: true,
    });
    expect(layout.count).toMatchObject({
        whole: true,
        clearOfCancel: true,
    });
    expect(layout.count?.text).toMatch(/^\d+ of 6 pages$/u);
    expect(layout.caret).toMatchObject({
        whole: true,
        clearOfCancel: true,
    });
    const clock = layout.clock;
    expect(clock, 'elapsed clock').toBeTruthy();
    expect(clock!.whole || clock!.shownArea === 0, JSON.stringify(clock)).toBe(true);
    if (clock!.whole) {
        const overlaps = (
            a: {
                left: number;
                right: number;
                top: number;
                bottom: number;
            },
            b: {
                left: number;
                right: number;
                top: number;
                bottom: number;
            },
        ) => a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
        for (const [name, other] of Object.entries({
            cancel: layout.cancel,
            count: layout.count!.rect,
            caret: layout.caret!.rect,
        })) {
            expect(overlaps(clock!.rect, other), `clock clear of ${name}: ${JSON.stringify(layout)}`).toBe(false);
        }
    }
    expect(layout.detail?.text.length).toBeGreaterThan(0);
    expect(layout.detail?.shownWidth).toBeGreaterThan(0);
}

const sessionFixture = createElectronE2ESessionFixture({sessionName: () => `e2e-scan-cleanup-toolbar-contract-${Date.now()}`});

// The packaged release verifier (scripts/release/verifyPackagedScanCleanup.ts)
// drives this exact toolbar contract over CDP, but it only executes at
// release time, so UI drift against it surfaces days later inside a release
// campaign (issue #82's tail: the #68/#70 toolbar redesign silently broke the
// counter copy and the meter's attribute shape, killing three release
// attempts). This blocking test pins the same contract against the dev app on
// every relevant change: a parseable completed/total detection counter, a
// cancellable in-flight detection, cleanup queueable while detection runs,
// and a run meter that reports the queued analysis phase.
describe('scan cleanup toolbar contract', () => {
    it('reveals the cleaned spread without blank or skeleton frames and fits the opening leaf vertically', async () => {
        const session = sessionFixture.getSession();
        const naturalSize = await session.page.evaluate(() => [window.innerWidth, window.innerHeight]);
        const scratch = await mkdtemp(join(tmpdir(), 'scan-cleanup-spread-'));
        const sourcePath = join(scratch, 'spread.pdf');
        try {
            const canvas = createCanvas(1650, 1275);
            const context = canvas.getContext('2d');
            context.fillStyle = '#f5f5f5';
            context.fillRect(0, 0, 1650, 1275);
            context.fillStyle = '#1f1f1f';
            for (let leaf = 0; leaf < 2; leaf += 1) {
                for (let line = 0; line < 22; line += 1) {
                    for (let column = 0; column < 26; column += 1) {
                        context.fillRect(leaf * 825 + 110 + column * 22, 112 + line * 46, 13, 18);
                    }
                }
            }
            const pdf = await PDFDocument.create();
            const image = await pdf.embedPng(canvas.toBuffer('image/png'));
            pdf.addPage([792, 612]).drawImage(image, {x: 0, y: 0, width: 792, height: 612});
            await writeFile(sourcePath, await pdf.save());
            await session.command('windowResize', [1440, 900]);
            await openPdfInApp(session.page, sourcePath, 60_000);
            await waitForPdfLoaded(session.page, 60_000);
            await waitForViewerInteractive(session.page, 60_000);
            await clickVisibleToolbarButton(session.page, 'Scan cleanup');
            await session.page.waitForSelector('.scan-cleanup-surface', {timeout: 15_000, visible: true});
            await session.page.waitForFunction(
                () =>
                    document.querySelector('.scan-cleanup-surface')?.getAttribute('data-detection-status') === 'completed' &&
                    [...document.querySelectorAll<HTMLImageElement>('.preview-pane img.preview-pixel')].some(
                        (img) => img.complete && img.naturalWidth > 0,
                    ),
                {timeout: 90_000},
            );
            await session.page.evaluate(() => {
                const state = window as typeof window & {
                    __cleanupFrames?: Array<{
                        scanVisible: boolean;
                        skeletonVisible: boolean;
                        pdfCanvasPainted: boolean;
                        blankViewport: boolean;
                    }>;
                    __stopCleanupFrames?: () => void;
                };
                const visible = (element: Element) => {
                    if (!(element instanceof HTMLElement) || !element.isConnected) {
                        return false;
                    }
                    for (let current: HTMLElement | null = element; current; current = current.parentElement) {
                        const style = getComputedStyle(current);
                        if (style.display === 'none' || style.visibility === 'hidden' || Number(style.opacity || '1') === 0) {
                            return false;
                        }
                    }
                    const rect = element.getBoundingClientRect();
                    return (
                        rect.width > 1 &&
                        rect.height > 1 &&
                        rect.bottom > 0 &&
                        rect.right > 0 &&
                        rect.top < innerHeight &&
                        rect.left < innerWidth
                    );
                };
                const hasPaintedInk = (canvas: HTMLCanvasElement) => {
                    const context = canvas.getContext('2d');
                    if (!context || canvas.width === 0 || canvas.height === 0) {
                        return false;
                    }
                    const stepX = Math.max(1, Math.floor(canvas.width / 24));
                    const stepY = Math.max(1, Math.floor(canvas.height / 24));
                    const {data} = context.getImageData(0, 0, canvas.width, canvas.height);
                    for (let y = 0; y < canvas.height; y += stepY) {
                        for (let x = 0; x < canvas.width; x += stepX) {
                            const offset = (y * canvas.width + x) * 4;
                            const alpha = data[offset + 3] ?? 0;
                            if (
                                alpha > 0 &&
                                ((data[offset] ?? 255) < 220 || (data[offset + 1] ?? 255) < 220 || (data[offset + 2] ?? 255) < 220)
                            ) {
                                return true;
                            }
                        }
                    }
                    return false;
                };
                const frames: NonNullable<typeof state.__cleanupFrames> = [];
                state.__cleanupFrames = frames;
                let raf = 0;
                const tick = () => {
                    const scanVisible = [...document.querySelectorAll('.scan-cleanup-surface')].some(visible);
                    const skeletonVisible =
                        !scanVisible &&
                        [...document.querySelectorAll('.document-page-skeleton, .page-skeleton, [data-skeleton]')].some(visible);
                    const pdfCanvasPainted = [
                        ...document.querySelectorAll<HTMLCanvasElement>(
                            '.page_canvas canvas, .pdf-page canvas, .page_container canvas, .page canvas',
                        ),
                    ].some((item) => !item.closest('.scan-cleanup-surface') && visible(item) && hasPaintedInk(item));
                    frames.push({scanVisible, skeletonVisible, pdfCanvasPainted, blankViewport: !scanVisible && !pdfCanvasPainted});
                    raf = requestAnimationFrame(tick);
                };
                raf = requestAnimationFrame(tick);
                state.__stopCleanupFrames = () => cancelAnimationFrame(raf);
            });
            await clickAsUser(session.page, SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR);
            await session.page.waitForFunction(
                () => {
                    const tab = document.querySelector('.tab-item.is-active, [role="tab"][aria-selected="true"]');
                    if (!tab?.textContent?.includes('— cleaned')) {
                        return false;
                    }
                    return [
                        ...document.querySelectorAll<HTMLCanvasElement>(
                            '.page_canvas canvas, .pdf-page canvas, .page_container canvas, .page canvas',
                        ),
                    ].some((item) => {
                        if (item.closest('.scan-cleanup-surface') || !item.width || !item.height || !item.checkVisibility()) {
                            return false;
                        }
                        const rect = item.getBoundingClientRect();
                        if (rect.width <= 50 || rect.height <= 50 || rect.bottom <= 0 || rect.top >= innerHeight) {
                            return false;
                        }
                        const context = item.getContext('2d');
                        if (!context) {
                            return false;
                        }
                        const stepX = Math.max(1, Math.floor(item.width / 24));
                        const stepY = Math.max(1, Math.floor(item.height / 24));
                        const {data} = context.getImageData(0, 0, item.width, item.height);
                        for (let y = 0; y < item.height; y += stepY) {
                            for (let x = 0; x < item.width; x += stepX) {
                                const offset = (y * item.width + x) * 4;
                                if (
                                    (data[offset + 3] ?? 0) > 0 &&
                                    ((data[offset] ?? 255) < 220 || (data[offset + 1] ?? 255) < 220 || (data[offset + 2] ?? 255) < 220)
                                ) {
                                    return true;
                                }
                            }
                        }
                        return false;
                    });
                },
                {timeout: 120_000},
            );
            const metrics = await session.page.evaluate(() => {
                const state = window as typeof window & {
                    __cleanupFrames?: Array<{skeletonVisible: boolean; blankViewport: boolean}>;
                    __stopCleanupFrames?: () => void;
                };
                state.__stopCleanupFrames?.();
                const frames = state.__cleanupFrames ?? [];
                const canvas = [
                    ...document.querySelectorAll<HTMLCanvasElement>(
                        '.page_canvas canvas, .pdf-page canvas, .page_container canvas, .page canvas',
                    ),
                ].find((item) => !item.closest('.scan-cleanup-surface') && item.width > 0 && item.height > 0 && item.checkVisibility());
                const viewport = canvas?.closest('.viewerContainer, .pdf-viewer-viewport, .document-viewport, [class*="viewport"]');
                return {
                    frameCount: frames.length,
                    blankFrameCount: frames.filter((frame) => frame.blankViewport).length,
                    skeletonFrameCount: frames.filter((frame) => frame.skeletonVisible).length,
                    pageHeight: canvas?.getBoundingClientRect().height ?? 0,
                    viewportHeight: viewport?.getBoundingClientRect().height ?? 0,
                };
            });
            expect(metrics.frameCount).toBeGreaterThan(0);
            expect(metrics.blankFrameCount, JSON.stringify(metrics)).toBe(0);
            expect(metrics.skeletonFrameCount, JSON.stringify(metrics)).toBe(0);
            expect(metrics.pageHeight).toBeGreaterThan(0);
            expect(metrics.viewportHeight).toBeGreaterThan(0);
            expect(metrics.pageHeight, JSON.stringify(metrics)).toBeLessThanOrEqual(metrics.viewportHeight * 1.05);
        } finally {
            await session.command('windowResize', naturalSize);
            await rm(scratch, {recursive: true, force: true});
        }
    });

    it('keeps the detection counter, queued cleanup, and run meter contract the release verifier relies on', async () => {
        const session = sessionFixture.getSession();
        expect(session).toBeTruthy();

        const otherPath = await createLargeScannedFixturePdf('scan-cleanup-toolbar-other.pdf', 2, 0);
        await openPdfInApp(session.page, otherPath);
        await waitForPdfLoaded(session.page);
        const readerRow = await session.page.evaluate(readToolbarRow);

        // Enough pages that detection is reliably observable in flight, without
        // the viewer-cache color marker stamped over the heading text.
        const contractScratch = await mkdtemp(join(tmpdir(), 'scan-cleanup-toolbar-contract-'));
        const sourcePath = join(contractScratch, 'scan-cleanup-toolbar-contract.pdf');
        try {
            const pdf = await PDFDocument.create();
            for (let pageNumber = 1; pageNumber <= 6; pageNumber += 1) {
                const canvas = createCanvas(1224, 1584);
                const context = canvas.getContext('2d');
                context.fillStyle = '#f8f7f3';
                context.fillRect(0, 0, 1224, 1584);
                context.fillStyle = '#242424';
                context.font = `bold 54px ${FIXTURE_SERIF_FONT_FAMILY}`;
                context.fillText(`Scan cleanup contract page ${String(pageNumber)}`, 110, 150);
                context.font = `28px ${FIXTURE_SERIF_FONT_FAMILY}`;
                for (let line = 0; line < 34; line += 1) {
                    context.fillText(`Scanned page sample row ${String(line + 1).padStart(2, '0')}`, 110, 250 + line * 34);
                }
                const image = await pdf.embedJpg(canvas.toBuffer('image/jpeg', 0.78));
                pdf.addPage([612, 792]).drawImage(image, {x: 0, y: 0, width: 612, height: 792});
            }
            await writeFile(sourcePath, await pdf.save());
            await openPdfInApp(session.page, sourcePath, 90_000);
            await waitForPdfLoaded(session.page, 90_000);
            await waitForViewerInteractive(session.page, 90_000);

            await clickVisibleToolbarButton(session.page, 'Scan cleanup');
            await session.page.waitForSelector('.scan-cleanup-surface', {
                timeout: 10_000,
                visible: true,
            });

            // Detection in flight: counter exposes a completed/total pair, the
            // detection is cancellable, and the primary action stays enabled so
            // cleanup can be queued behind detection. The wait itself is the
            // assertion; it throws after 90s if the contract never holds.
            await waitForFunctionInPage(
                session.page,
                (expectedTotal: number, primaryActionSelector: string, toolbarCountSelector: string, cancelDetectionSelector: string) => {
                    const action = document.querySelector<HTMLButtonElement>(primaryActionSelector);
                    const status = document.querySelector<HTMLElement>(toolbarCountSelector);
                    const text = status?.getAttribute('aria-label') ?? status?.textContent ?? '';
                    const match = /(\d+)\D+(\d+)/u.exec(text);
                    // The meter names the analysis step (contract I4) instead of a bare
                    // counter that sits at zero while page images are read.
                    const detail = document.querySelector('.scan-cleanup-activity-detail')?.textContent?.trim() ?? '';
                    return (
                        action?.disabled === false &&
                        document.querySelector(cancelDetectionSelector) !== null &&
                        detail.length > 0 &&
                        match !== null &&
                        Number(match[2]) === expectedTotal &&
                        Number(match[1]) < expectedTotal
                    );
                },
                {timeout: 90_000},
                6,
                SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR,
                SCAN_CLEANUP_TOOLBAR_COUNT_SELECTOR,
                SCAN_CLEANUP_TOOLBAR_CANCEL_DETECTION_SELECTOR,
            );

            // At the default window size the meter got an action button's width:
            // the count painted through the cancel button and the clock was cut
            // (#967). Every painted glyph of the phase, current count and caret
            // must sit inside the boxes that clip it and clear of the button. The
            // clock may wrap onto the meter's hidden second row, but it is either
            // shown whole and clear of the button, count and caret, or not at all.
            // At the default window and at narrow windows (#976), as a person
            // resizes it, while analysis runs.
            const naturalSize = await session.page.evaluate(() => [window.innerWidth, window.innerHeight]);
            expectDetectionLayout(await readDetectionLayout(session.page), readerRow);
            try {
                for (const width of [690, 600]) {
                    await session.command('windowResize', [width, naturalSize[1]]);
                    expectDetectionLayout(await readDetectionLayout(session.page), readerRow);
                }
            } catch (error) {
                await session.command('windowResize', naturalSize).catch(() => undefined);
                throw error;
            }
            await session.command('windowResize', naturalSize);
            if (naturalSize[0] !== undefined) {
                await waitForFunctionInPage(
                    session.page,
                    (expectedWidth: number) => window.innerWidth === expectedWidth,
                    {timeout: 5_000},
                    naturalSize[0],
                );
            }

            const settingsPosition = () =>
                session.page.evaluate(() => ({
                    surface: document.querySelector('.scan-cleanup-surface')!.getBoundingClientRect().top,
                    panel: document.querySelector('.scan-cleanup-settings-scroll')!.getBoundingClientRect().top,
                    layout: document.querySelector('[aria-label="Page layout"]')!.getBoundingClientRect().top,
                }));
            const analyzingPosition = await settingsPosition();
            // The cancel button beside the meter takes a person's click and stops
            // detection; Re-detect then starts it again for the queue checks below.
            await clickAsUser(session.page, SCAN_CLEANUP_TOOLBAR_CANCEL_DETECTION_SELECTOR);
            await waitForFunctionInPage(
                session.page,
                (cancelDetectionSelector: string) => {
                    const redetect = document.querySelector<HTMLButtonElement>('.scan-thumbnail-redetect');
                    return (
                        document.querySelector(cancelDetectionSelector) === null &&
                        document.querySelector('.scan-cleanup-toolbar-error') === null &&
                        redetect?.disabled === false
                    );
                },
                {timeout: 15_000},
                SCAN_CLEANUP_TOOLBAR_CANCEL_DETECTION_SELECTOR,
            );
            expect(await settingsPosition()).toEqual(analyzingPosition);
            await clickAsUser(session.page, '.scan-thumbnail-redetect');
            await session.page.waitForSelector(SCAN_CLEANUP_TOOLBAR_CANCEL_DETECTION_SELECTOR, {timeout: 10_000});
            expect(await settingsPosition()).toEqual(analyzingPosition);

            // Queue cleanup while detection is still running: the run meter must
            // appear and report the queued analysis phase as readable text,
            // and the primary action must remain enabled (it becomes cancel).
            await clickAsUser(session.page, SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR);
            await waitForFunctionInPage(
                session.page,
                (runMeterSelector: string, primaryActionSelector: string) => {
                    const meter = document.querySelector<HTMLElement>(runMeterSelector);
                    const action = document.querySelector<HTMLButtonElement>(primaryActionSelector);
                    return meter !== null && (meter.textContent ?? '').trim().length > 0 && action?.disabled === false;
                },
                {timeout: 10_000},
                SCAN_CLEANUP_RUN_METER_SELECTOR,
                SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR,
            );
            // A run queued behind detection continues the analysis account in the
            // same meter instead of replacing it with a new layout.
            const queuedStatus = await session.page.evaluate((runMeterSelector: string) => {
                const meter = document.querySelector<HTMLElement>(runMeterSelector);
                return {
                    phase: meter?.dataset.phase ?? '',
                    text: meter?.textContent?.trim() ?? '',
                };
            }, SCAN_CLEANUP_RUN_METER_SELECTOR);
            expect(queuedStatus.phase).toBe('analyze');
            expect(queuedStatus.text).toContain('Analyze');

            // Cancel the queued run: the meter clears while detection continues.
            await clickAsUser(session.page, SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR);
            await waitForFunctionInPage(
                session.page,
                (runMeterSelector: string, cancelDetectionSelector: string) =>
                    document.querySelector(runMeterSelector) === null && document.querySelector(cancelDetectionSelector) !== null,
                {timeout: 10_000},
                SCAN_CLEANUP_RUN_METER_SELECTOR,
                SCAN_CLEANUP_TOOLBAR_CANCEL_DETECTION_SELECTOR,
            );
            // The source-page rail paints page images; it stayed blank placeholders
            // while the workspace never marked its thumbnail list active.
            await waitForFunctionInPage(
                session.page,
                () => document.querySelectorAll('.scan-thumbnail-list img, .scan-thumbnail-list canvas').length > 0,
                {timeout: 30_000},
            );

            // Let detection settle, then run the same six-page document to
            // completion. The blocking contract must cover the generated PDF,
            // not only the controls that start it.
            // Each wait's timeout bounds one phase, not the journey. From the
            // detection cancel on they add up to 300s (15 + 10 + 10 + 10 + 30 +
            // 30 + 180 + 15), and with opening and detection to 670s. The 360s
            // test timeout is the separate bound on the whole journey, so phases
            // that each stay within their own limit can still fail it together.
            await waitForFunctionInPage(
                session.page,
                (primaryActionSelector: string, cancelDetectionSelector: string, runMeterSelector: string) => {
                    const action = document.querySelector<HTMLButtonElement>(primaryActionSelector);
                    return (
                        document.querySelector(cancelDetectionSelector) === null &&
                        document.querySelector(runMeterSelector) === null &&
                        action?.disabled === false &&
                        (action.textContent ?? '').includes('Clean up')
                    );
                },
                {timeout: 30_000},
                SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR,
                SCAN_CLEANUP_TOOLBAR_CANCEL_DETECTION_SELECTOR,
                SCAN_CLEANUP_RUN_METER_SELECTOR,
            );
            await clickAsUser(session.page, SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR);
            // Detection has settled, so this is an executing cleanup, not queued
            // analysis. Observe the other document's toolbar beside that live run.
            await waitForFunctionInPage(
                session.page,
                (selector: string) =>
                    document.querySelector('.scan-cleanup-workspace[aria-busy="true"]') !== null &&
                    document.querySelector(selector)?.getAttribute('data-phase') === 'clean' &&
                    document.querySelector(selector)?.getAttribute('data-step') === 'clean',
                {timeout: 30_000},
                SCAN_CLEANUP_RUN_METER_SELECTOR,
            );
            await activateWorkspaceTab(session, 0);
            await waitForPdfLoaded(session.page);
            await clickAsUser(session.page, 'button[aria-label="More tools"]');
            const command = await (
                await session.page.waitForFunction(
                    () => {
                        const icon = [...document.querySelectorAll<HTMLElement>('.overflow-menu-scan-cleanup-icon')].find((element) =>
                            element.checkVisibility(),
                        );
                        const item = icon?.closest<HTMLElement>('[role^="menuitem"]');
                        if (!icon || !item) {
                            return null;
                        }
                        return {
                            label: (item.textContent ?? '').trim(),
                            runningDot: icon.querySelector('.overflow-menu-running-dot') !== null,
                            running:
                                document.querySelector(
                                    '.workspace-host[data-workspace-active="false"] .scan-cleanup-workspace[aria-busy="true"]',
                                ) !== null,
                            runCompleted: [...document.querySelectorAll<HTMLElement>('[data-slot="title"]')].some(
                                (title) => (title.textContent ?? '').trim() === 'Scan cleanup complete',
                            ),
                        };
                    },
                    {timeout: 30_000},
                )
            ).jsonValue();
            expect(command).toEqual({label: 'Scan cleanup', runningDot: false, running: true, runCompleted: false});
            await session.page.keyboard.press('Escape');
            await activateWorkspaceTab(session, 1);
            await session.page.waitForSelector(SCAN_CLEANUP_RUN_METER_SELECTOR, {timeout: 30_000});
            await waitForFunctionInPage(
                session.page,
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
            await waitForFunctionInPage(
                session.page,
                () =>
                    Array.from(document.querySelectorAll<HTMLElement>('[data-slot="title"]')).some(
                        (title) => (title.textContent ?? '').trim() === 'Scan cleanup complete',
                    ),
                {timeout: 15_000},
            );

            const outputState = await readWorkspaceStateValues(session.page, ['originalPath']);
            const outputPath = typeof outputState.originalPath === 'string' ? outputState.originalPath : null;
            expect(outputPath).toBeTruthy();
            expect(outputPath).not.toBe(sourcePath);
            expect(outputPath).toMatch(/— cleaned\.pdf$/u);
            expect(existsSync(outputPath!)).toBe(true);
            expect(statSync(outputPath!).size).toBeGreaterThan(0);
            expect(await readPdfPageSnapshots(outputPath!)).toEqual(
                Array.from({length: 6}, (_, index) => ({
                    pageNumber: index + 1,
                    rotation: 0,
                    textSnippet: '',
                })),
            );
            const outputRasterMetrics = await Promise.all(
                Array.from({length: 6}, (_, index) => renderPdfCanvasFidelityMetrics(outputPath!, index + 1)),
            );
            for (const [index, metrics] of outputRasterMetrics.entries()) {
                expect(isPdfCanvasInkCoverageSane(metrics), `page ${String(index + 1)} raster ink coverage`).toBe(true);
            }
        } finally {
            await rm(contractScratch, {recursive: true, force: true});
        }
    }, 360_000);
});

// SC-04 (#1364): the completion toast's Save As saves the cleaned output it was
// raised for, even after another tab is active. The toast lasts only a few
// seconds, so the test clicks it as soon as the state it needs is on screen.
describe('scan cleanup completion Save As', () => {
    const startCleanupSession = async (savedPath: string, sourcePath: string) => {
        const session = await startElectronE2ESession(`e2e-scan-cleanup-save-as-${Date.now()}`, {
            clean: true,
            initialOpenPaths: [sourcePath],
            extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: savedPath},
        });
        try {
            const {page} = session;
            await waitForPdfLoaded(page, 90_000);
            await waitForViewerInteractive(page, 90_000);
            await clickVisibleToolbarButton(page, 'Scan cleanup');
            await page.waitForSelector('.scan-cleanup-surface', {
                timeout: 10_000,
                visible: true,
            });
            await waitForFunctionInPage(
                page,
                (primaryActionSelector: string) => {
                    const action = document.querySelector<HTMLButtonElement>(primaryActionSelector);
                    return action?.disabled === false && (action.textContent ?? '').includes('Clean up');
                },
                {timeout: 120_000},
                SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR,
            );
            await clickAsUser(page, SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR);
            await waitForFunctionInPage(
                page,
                () =>
                    Array.from(document.querySelectorAll<HTMLElement>('[data-slot="title"]')).some(
                        (title) => (title.textContent ?? '').trim() === 'Scan cleanup complete',
                    ),
                {timeout: 180_000},
            );
            return session;
        } catch (error) {
            await session.stop({preserveArtifacts: true});
            throw error;
        }
    };
    const clickToastSaveAs = (page: Page) =>
        clickFoundAsUser(
            page,
            () =>
                Array.from(document.querySelectorAll<HTMLButtonElement>('button'))
                    .filter((button) => button.textContent?.trim() === 'Save as…' && button.checkVisibility())
                    .at(-1),
            null,
            {description: 'toast Save As'},
        );

    it('refuses a reopened file at the completed output path', async () => {
        const scratch = await mkdtemp(join(tmpdir(), 'scan-cleanup-reopened-save-as-'));
        const savedPath = join(scratch, 'must-not-save-replacement.pdf');
        const sourcePath = await createLargeScannedFixturePdf('scan-cleanup-reopened-source.pdf', 6, 0);
        const session = await startCleanupSession(savedPath, sourcePath);
        try {
            const outputPath = (await readWorkspaceStateValues(session.page, ['originalPath'])).originalPath;
            if (typeof outputPath !== 'string') {
                throw new Error('The cleaned output path is missing');
            }
            await clickAsUser(session.page, '.editor-pane.is-active .tab.is-active .tab-close');
            await clickFoundAsUser(
                session.page,
                () =>
                    Array.from(document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')).find(
                        (button) => button.textContent?.trim() === 'Discard changes',
                    ),
                null,
                {description: 'discard the completed output'},
            );
            await expect
                .poll(async () => (await readWorkspaceStateValues(session.page, ['originalPath'])).originalPath, {timeout: 10_000})
                .not.toBe(outputPath);
            await openPdfInApp(session.page, outputPath, 30_000);
            await waitForPdfLoaded(session.page, 30_000);
            await clickToastSaveAs(session.page);
            await expect
                .poll(
                    async () => ({
                        warned: await session.page.evaluate(() =>
                            document.body.innerText.includes(
                                'Save As is no longer available from this notification. Use Save As in the cleaned PDF tab, or reopen the PDF.',
                            ),
                        ),
                        saved: existsSync(savedPath),
                    }),
                    {timeout: 10_000},
                )
                .toEqual({
                    warned: true,
                    saved: false,
                });
        } finally {
            await session.stop();
            await rm(scratch, {
                recursive: true,
                force: true,
            });
        }
    }, 600_000);

    it('warns when Save As replaced the completed output identity', async () => {
        const scratch = await mkdtemp(join(tmpdir(), 'scan-cleanup-renamed-save-as-'));
        const savedPath = join(scratch, 'renamed-output.pdf');
        const sourcePath = await createLargeScannedFixturePdf('scan-cleanup-renamed-source.pdf', 6, 0);
        const session = await startCleanupSession(savedPath, sourcePath);
        try {
            // The toolbar saves the output under a new path while the completion
            // notice is still available. Its captured instance is now gone.
            await clickAsUser(session.page, '#editor-global-toolbar-host .save-split-trigger');
            await clickFoundAsUser(
                session.page,
                () =>
                    Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(
                        (item) => item.textContent?.includes('Save As') && item.checkVisibility(),
                    ),
                null,
                {description: 'toolbar Save As'},
            );
            await expect.poll(() => existsSync(savedPath), {timeout: 60_000}).toBe(true);
            await expect
                .poll(async () => (await readWorkspaceStateValues(session.page, ['originalPath'])).originalPath, {timeout: 30_000})
                .toBe(savedPath);
            const firstSaveMtime = statSync(savedPath).mtimeMs;
            await waitForPdfLoaded(session.page, 30_000);
            await waitForViewerInteractive(session.page, 30_000);
            await clickToastSaveAs(session.page);
            await expect
                .poll(
                    async () => ({
                        activePath: (await readWorkspaceStateValues(session.page, ['originalPath'])).originalPath,
                        rendered: await session.page.$eval(
                            '.workspace-host[data-workspace-active="true"]',
                            (host) => host.querySelectorAll('.page_container--rendered').length > 0,
                        ),
                        unchanged: statSync(savedPath).mtimeMs === firstSaveMtime,
                        warning: await session.page.evaluate(() =>
                            document.body.innerText.includes(
                                'Save As is no longer available from this notification. Use Save As in the cleaned PDF tab, or reopen the PDF.',
                            ),
                        ),
                    }),
                    {timeout: 10_000},
                )
                .toEqual({
                    activePath: savedPath,
                    rendered: true,
                    unchanged: true,
                    warning: true,
                });
        } finally {
            await session.stop();
            await rm(scratch, {
                recursive: true,
                force: true,
            });
        }
    }, 600_000);

    it('saves the cleaned output, not the tab that is active when the toast is clicked', async () => {
        // This case owns a configured session; release the file's shared one first.
        await sessionFixture.stop();
        for (const leaveDuringSave of [false, true]) {
            const scratch = await mkdtemp(join(tmpdir(), 'scan-cleanup-save-as-'));
            const savedPath = join(scratch, 'saved-from-toast.pdf');
            const sourcePath = await createLargeScannedFixturePdf('scan-cleanup-save-as-source.pdf', 6, 0);
            const sourceSha = createHash('sha256').update(readFileSync(sourcePath)).digest('hex');
            let session: Awaited<ReturnType<typeof startCleanupSession>> | undefined;
            try {
                session = await startCleanupSession(savedPath, sourcePath);
                await setTabMemoryPolicyForE2E(session.page, 'aggressive');
                const outputPath = (await readWorkspaceStateValues(session.page, ['originalPath'])).originalPath;
                if (typeof outputPath !== 'string' || !outputPath.endsWith('— cleaned.pdf')) {
                    throw new Error(`The cleanup output is not the active document: ${String(outputPath)}`);
                }
                // Observe uninterrupted Save As from the painted output. The
                // other variant retains the toast action from a different tab.
                if (leaveDuringSave) {
                    await activateWorkspaceTab(session, 0);
                } else {
                    await waitForPdfLoaded(session.page, 30_000);
                }
                const settlementErrors: string[] = [];
                session.page.on('console', (message) => {
                    if (/recovery settlement failed|Recovery protection is unavailable/u.test(message.text())) {
                        settlementErrors.push(message.text());
                    }
                });
                // The continuous oracle starts after the output paints; the
                // navigation variant also records its intentional tab changes.
                await installCommittedSurfaceSampler(session.page, {sampleCanvasPixels: true});
                await clickToastSaveAs(session.page);
                if (leaveDuringSave) {
                    await waitForFunctionInPage(
                        session.page,
                        () => document.querySelector('.tab.is-active')?.textContent?.includes('saved-from-toast.pdf') === true,
                        {timeout: 30_000},
                    );
                    await activateWorkspaceTab(session, 0);
                    // Under the aggressive policy the inactive view unmounts. Wait
                    // until its document host also leaves after the save settles,
                    // so returning cannot hide a late settlement error by remounting.
                    await waitForFunctionInPage(
                        session.page,
                        () =>
                            document.querySelectorAll('.workspace-host').length === 1 &&
                            document.querySelectorAll('.document-session-host').length === 1,
                        {timeout: 30_000},
                    );
                    await activateWorkspaceTab(session, 1);
                }
                await expect.poll(() => existsSync(savedPath), {timeout: 60_000}).toBe(true);
                expect(createHash('sha256').update(readFileSync(savedPath)).digest('hex')).not.toBe(sourceSha);
                await waitForPdfLoaded(session.page, 30_000);
                await waitForViewerInteractive(session.page, 30_000);
                await waitForWorkspaceToolbarIdle(session.page);
                const trace = await stopCommittedSurfaceSampler(session.page);
                const blankFrames = trace.frames.filter((frame) => frame.kind === 'blank').map((frame) => frame.elapsedMs);
                const recoveryWarning = await session.page.evaluate(() =>
                    /PDF saved, but recovery could not be updated|Latest edits are not protected/u.test(document.body.innerText),
                );
                const painted = trace.frames.at(-1)?.canvasAuthorityReady === true && trace.frames.at(-1)?.canvasNonblank === true;
                console.log(
                    'Cleanup output Save As transition:',
                    JSON.stringify({leaveDuringSave, settlementErrors, blankFrames, recoveryWarning, painted}),
                );
                expect.soft(settlementErrors, 'Saving a cleaned output must also settle its recovery state').toEqual([]);
                expect.soft(recoveryWarning, 'Save As must not leave a recovery warning').toBe(false);
                expect.soft(painted, 'The saved output must paint when selected again').toBe(true);
                expect(await readPdfPageSnapshots(savedPath), 'The published PDF must load with all six output pages').toHaveLength(6);
                if (!leaveDuringSave) {
                    expect.soft(blankFrames, 'Save As must keep the cleaned page visible throughout publication').toEqual([]);
                }
            } finally {
                await session?.stop({preserveArtifacts: true});
                await rm(sourcePath, {force: true});
                await rm(scratch, {
                    recursive: true,
                    force: true,
                });
            }
        }
    }, 600_000);
});
