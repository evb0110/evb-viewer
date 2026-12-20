import type { JSHandle, Page } from 'puppeteer-core';
import * as v from 'valibot';
import { getSessionInfo } from '@scripts/electron-run/electronRunSessionArtifacts';
import { startElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import { evaluateInPage, waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { callWorkspaceCommand, getWorkspaceToolbarSnapshot } from '@tests/e2e/electron/helpers/workspaceExpose';
import { readProcessStartEpochMs } from '@scripts/diagnostics/processTreeMemory';
import { startRendererFrameStream } from '@scripts/diagnostics/startRendererFrameStream';
import type { IPageCapture } from '@scripts/diagnostics/pageCaptureMatch';

/** One visual sample of the document viewport: pages that intersect it and are not showing final content. */
export interface IVisualSample {
    atEpochMs: number;
    /** Viewport scroll offset, the evidence that the input script moved the view. */
    scroll: { top: number; left: number };
    visible: number[];
    blank: number[];
    stale: number[];
}

/**
 * What the M01 harness needs from an application under test. M07 adds a
 * second implementation for the native binary; the cases and metrics stay.
 */
export interface IAppSession {
    rootPid: number;
    processStartEpochMs: number;
    /** Renderer clock minus harness clock, measured once; both are wall-clock epochs on one host. */
    clockOffsetMs: number;
    /** The app's own "shell is interactive" signal, epoch ms. */
    waitForShellSignal: (timeoutMs: number) => Promise<number>;
    /** The app's own "first correct page" signal, epoch ms, or null when the app emits none for this document kind. */
    waitForFirstPageSignal: (timeoutMs: number) => Promise<number | null>;
    /** First frame (epoch ms) in which `page` is the dominant visible page and shows final content. */
    waitForPageReady: (page: number, timeoutMs: number) => Promise<number>;
    /** First frame (epoch ms) in which every visible page shows final content, or null on timeout. */
    waitForViewSettled: (timeoutMs: number) => Promise<number | null>;
    capturePage: (page: number) => Promise<IPageCapture>;
    pageCount: () => Promise<number>;
    startVisualTrace: () => Promise<void>;
    stopVisualTrace: () => Promise<IVisualSample[]>;
    /** Suspends and resumes sampling without discarding samples; both return the renderer's epoch ms at that moment. */
    pauseVisualTrace: () => Promise<number>;
    resumeVisualTrace: () => Promise<number>;
    /** One wheel notch over the document viewport; `atFraction` positions the pointer within it (default centre). */
    wheel: (input: { deltaX?: number; deltaY?: number; zoomModifier?: boolean; atFraction?: { x: number; y: number } }) => Promise<void>;
    setZoom: (factor: number) => Promise<void>;
    fitWidth: () => Promise<void>;
    goToPage: (page: number) => Promise<void>;
    describe: () => Promise<Record<string, unknown>>;
    stop: () => Promise<void>;
}

export interface IAppUnderTest {
    name: string;
    launch: (documentPath: string | null) => Promise<IAppSession>;
}

/** The in-page reader `installViewReader` publishes on `window`. */
interface IPageViewReader {
    nowEpoch: () => number;
    readView: () => {
        viewport: DOMRect;
        visible: Array<{ page: number; rect: DOMRect; overlap: number; state: 'ready' | 'stale' | 'blank' }>;
    };
    start: () => void;
    pause: () => number;
    resume: () => number;
    stop: () => unknown;
}

declare global {
    interface Window {
        __evbBaselineReadView?: IPageViewReader;
    }
}

const SAMPLE_LIMIT = 40_000;
const CAPTURE_TIMEOUT_MS = 15_000;

/**
 * Installs one in-page reader of the document viewport. A PDF page is final
 * when the viewer marks it rendered with a drawn canvas, stale when only the
 * low-detail preview is drawn, blank otherwise. A DjVu page is final when its
 * source visual is `fresh` and stale when an older image is still shown. These
 * are the signals `diag:pdf-navigation-blink-trace` classifies.
 */
async function installViewReader(page: Page, sampleLimit: number) {
    await evaluateInPage(
        page,
        (limit: number) => {
            type TState = 'ready' | 'stale' | 'blank';
            const intersects = (rect: DOMRect, viewport: DOMRect) =>
                Math.min(rect.right, viewport.right) - Math.max(rect.left, viewport.left) >= 8 &&
                Math.min(rect.bottom, viewport.bottom) - Math.max(rect.top, viewport.top) >= 8;
            const findViewport = (pageElement: Element | null) => {
                const pdfViewer =
                    document.querySelector<HTMLElement>('.editor-pane.is-active #pdf-viewer') ??
                    document.querySelector<HTMLElement>('#pdf-viewer');
                if (pdfViewer) {
                    return pdfViewer;
                }
                let current = pageElement?.parentElement ?? null;
                while (current) {
                    const overflow = window.getComputedStyle(current).overflowY;
                    if ((overflow === 'auto' || overflow === 'scroll') && current.clientHeight > 0) {
                        return current;
                    }
                    current = current.parentElement;
                }
                return document.documentElement;
            };
            const usable = (canvas: HTMLCanvasElement) => {
                const rect = canvas.getBoundingClientRect();
                return canvas.width > 0 && canvas.height > 0 && rect.width > 0 && rect.height > 0;
            };
            const readPages = () => {
                const pdfPages = Array.from(document.querySelectorAll<HTMLElement>('.page_container[data-page]')).map((element) => {
                    const rendered =
                        element.classList.contains('page_container--rendered') &&
                        Array.from(element.querySelectorAll<HTMLCanvasElement>('.page_canvas canvas')).some(usable);
                    const preview =
                        element.classList.contains('page_container--preview-drawn') &&
                        Array.from(element.querySelectorAll<HTMLCanvasElement>('.page_preview canvas')).some(usable);
                    // The viewer's own raster state: an older raster stretched to the new scale is stale (M07).
                    const stretched = element.dataset.pageRaster === 'stale';
                    const state: TState = rendered && !stretched ? 'ready' : rendered || preview || stretched ? 'stale' : 'blank';
                    return {
                        page: Number(element.dataset.page),
                        element,
                        visual: element.querySelector<HTMLElement>('.page_canvas') ?? element,
                        state,
                    };
                });
                const sourcePages = Array.from(
                    document.querySelectorAll<HTMLElement>('.document-source-viewer__page[data-page-number]'),
                ).map((element) => {
                    const image = element.querySelector<HTMLImageElement>('[data-testid="document-page-source-image"]');
                    const shown = Boolean(image?.complete && image.naturalWidth > 0);
                    const state: TState = element.dataset.pageSourceVisual === 'fresh' && shown ? 'ready' : shown ? 'stale' : 'blank';
                    return { page: Number(element.dataset.pageNumber), element, visual: image ?? element, state };
                });
                return [...pdfPages, ...sourcePages];
            };
            const readView = () => {
                const pages = readPages();
                const viewportElement = findViewport(pages[0]?.element ?? null);
                const viewport = viewportElement.getBoundingClientRect();
                const visible = pages
                    .map((entry) => {
                        const rect = entry.visual.getBoundingClientRect();
                        const overlap = Math.max(0, Math.min(rect.bottom, viewport.bottom) - Math.max(rect.top, viewport.top));
                        return { ...entry, rect, overlap };
                    })
                    .filter((entry) => intersects(entry.rect, viewport));
                return { viewport, visible, scroll: { top: viewportElement.scrollTop, left: viewportElement.scrollLeft } };
            };
            const nowEpoch = () => performance.timeOrigin + performance.now();
            const trace = {
                running: false,
                samples: [] as Array<{
                    atEpochMs: number;
                    scroll: { top: number; left: number };
                    visible: number[];
                    blank: number[];
                    stale: number[];
                }>,
            };
            const tick = () => {
                if (!trace.running) {
                    return;
                }
                const { visible, scroll } = readView();
                if (trace.samples.length < limit) {
                    trace.samples.push({
                        atEpochMs: nowEpoch(),
                        scroll,
                        visible: visible.map((entry) => entry.page),
                        blank: visible.filter((entry) => entry.state === 'blank').map((entry) => entry.page),
                        stale: visible.filter((entry) => entry.state === 'stale').map((entry) => entry.page),
                    });
                }
                window.requestAnimationFrame(tick);
            };
            window.__evbBaselineReadView = {
                nowEpoch,
                readView,
                start: () => {
                    trace.running = true;
                    trace.samples = [];
                    window.requestAnimationFrame(tick);
                },
                pause: () => {
                    trace.running = false;
                    return nowEpoch();
                },
                resume: () => {
                    trace.running = true;
                    window.requestAnimationFrame(tick);
                    return nowEpoch();
                },
                stop: () => {
                    trace.running = false;
                    return trace.samples;
                },
            };
        },
        sampleLimit,
    );
}

const visualSamplesSchema = v.array(
    v.object({
        atEpochMs: v.number(),
        scroll: v.object({ top: v.number(), left: v.number() }),
        visible: v.array(v.number()),
        blank: v.array(v.number()),
        stale: v.array(v.number()),
    }),
);
const captureRegionSchema = v.object({
    clip: v.object({ x: v.number(), y: v.number(), width: v.number(), height: v.number() }),
    pageFraction: v.object({ left: v.number(), top: v.number(), right: v.number(), bottom: v.number() }),
});
const toolbarSchema = v.looseObject({
    totalPages: v.optional(v.number()),
    currentPage: v.optional(v.number()),
    effectiveZoom: v.optional(v.number()),
});

async function readEpochNumber(handlePromise: Promise<JSHandle<unknown>>) {
    const handle = await handlePromise;
    try {
        return v.parse(v.number(), await handle.jsonValue());
    } finally {
        await handle.dispose();
    }
}

function createElectronSession(options: {
    page: Page;
    rootPid: number;
    processStartEpochMs: number;
    clockOffsetMs: number;
    stop: () => Promise<void>;
}): IAppSession {
    const { page } = options;
    const zoomModifier = process.platform === 'darwin' ? 'Meta' : 'Control';

    const readStartupMark = (name: string, timeoutMs: number) =>
        readEpochNumber(
            waitForFunctionInPage(
                page,
                (markName: string) => {
                    const entry = performance.getEntriesByName(markName)[0];
                    return entry ? performance.timeOrigin + entry.startTime : false;
                },
                { polling: 'raf', timeout: timeoutMs },
                name,
            ),
        );

    return {
        rootPid: options.rootPid,
        processStartEpochMs: options.processStartEpochMs,
        clockOffsetMs: options.clockOffsetMs,
        waitForShellSignal: (timeoutMs) => readStartupMark('evb:shell-interactive', timeoutMs),
        async waitForFirstPageSignal(timeoutMs) {
            const hasPdfViewer = await waitForFunctionInPage(
                page,
                () =>
                    document.querySelector('.page_container[data-page]') !== null ||
                    document.querySelector('.document-source-viewer__page[data-page-number]') !== null,
                { timeout: timeoutMs },
            ).then(() => evaluateInPage(page, () => document.querySelector('.page_container[data-page]') !== null));
            // The renderer marks `evb:first-page-painted` from the PDF initial visual commit only.
            return hasPdfViewer ? readStartupMark('evb:first-page-painted', timeoutMs) : null;
        },
        waitForPageReady: (target, timeoutMs) =>
            readEpochNumber(
                waitForFunctionInPage(
                    page,
                    (pageNumber: number) => {
                        const reader = window.__evbBaselineReadView!;
                        const { viewport, visible } = reader.readView();
                        const entry = visible.find((candidate) => candidate.page === pageNumber);
                        const dominant = entry !== undefined && entry.overlap >= Math.min(entry.rect.height, viewport.height) * 0.5;
                        return dominant && entry.state === 'ready' ? reader.nowEpoch() : false;
                    },
                    { polling: 'raf', timeout: timeoutMs },
                    target,
                ),
            ),
        async waitForViewSettled(timeoutMs) {
            try {
                return await readEpochNumber(
                    waitForFunctionInPage(
                        page,
                        () => {
                            const reader = window.__evbBaselineReadView!;
                            const { visible } = reader.readView();
                            return visible.length > 0 && visible.every((entry) => entry.state === 'ready') ? reader.nowEpoch() : false;
                        },
                        { polling: 'raf', timeout: timeoutMs },
                    ),
                );
            } catch {
                return null;
            }
        },
        async capturePage(target) {
            const region = v.parse(
                captureRegionSchema,
                await evaluateInPage(
                    page,
                    (pageNumber: number) => {
                        const { viewport, visible } = window.__evbBaselineReadView!.readView();
                        const entry = visible.find((candidate) => candidate.page === pageNumber);
                        if (!entry) {
                            throw new Error(`Page ${pageNumber} is not visible`);
                        }
                        const left = Math.max(entry.rect.left, viewport.left);
                        const top = Math.max(entry.rect.top, viewport.top);
                        const right = Math.min(entry.rect.right, viewport.right);
                        const bottom = Math.min(entry.rect.bottom, viewport.bottom);
                        return {
                            clip: { x: left, y: top, width: right - left, height: bottom - top },
                            pageFraction: {
                                left: (left - entry.rect.left) / entry.rect.width,
                                top: (top - entry.rect.top) / entry.rect.height,
                                right: (right - entry.rect.left) / entry.rect.width,
                                bottom: (bottom - entry.rect.top) / entry.rect.height,
                            },
                        };
                    },
                    target,
                ),
            );
            // A hidden window paints only on damage, so a capture of a settled page can wait forever for a
            // frame. An active screencast keeps the compositor producing frames, as session recordings do.
            const stream = await startRendererFrameStream(page, () => {}, { quality: 1, maxWidth: 64, maxHeight: 64 });
            try {
                const shot = await stream.client.send(
                    'Page.captureScreenshot',
                    { format: 'png', clip: { ...region.clip, scale: 1 }, captureBeyondViewport: false },
                    { timeout: CAPTURE_TIMEOUT_MS },
                );
                return { png: Buffer.from(shot.data, 'base64'), pageFraction: region.pageFraction };
            } finally {
                await stream.stop();
            }
        },
        async pageCount() {
            const snapshot = v.parse(toolbarSchema, await getWorkspaceToolbarSnapshot(page, { requireVisible: true }));
            if (!snapshot.totalPages) {
                throw new Error('The toolbar reports no page count');
            }
            return snapshot.totalPages;
        },
        startVisualTrace: () => evaluateInPage(page, () => window.__evbBaselineReadView!.start()),
        pauseVisualTrace: () => evaluateInPage(page, () => window.__evbBaselineReadView!.pause()),
        resumeVisualTrace: () => evaluateInPage(page, () => window.__evbBaselineReadView!.resume()),
        async stopVisualTrace() {
            return v.parse(visualSamplesSchema, await evaluateInPage(page, () => window.__evbBaselineReadView!.stop()));
        },
        async wheel(input) {
            const fraction = input.atFraction ?? { x: 0.5, y: 0.5 };
            const at = await evaluateInPage(
                page,
                (x: number, y: number) => {
                    const { viewport } = window.__evbBaselineReadView!.readView();
                    return { x: viewport.left + viewport.width * x, y: viewport.top + viewport.height * y };
                },
                fraction.x,
                fraction.y,
            );
            await page.mouse.move(at.x, at.y);
            if (input.zoomModifier) {
                await page.keyboard.down(zoomModifier);
            }
            try {
                await page.mouse.wheel({ deltaX: input.deltaX ?? 0, deltaY: input.deltaY ?? 0 });
            } finally {
                if (input.zoomModifier) {
                    await page.keyboard.up(zoomModifier);
                }
            }
        },
        async setZoom(factor) {
            await requireCommand(page, 'setCustomZoomFromDisplay', [factor]);
        },
        async fitWidth() {
            await requireCommand(page, 'handleFitWidth', []);
        },
        async goToPage(target) {
            await requireCommand(page, 'handleGoToPage', [target]);
        },
        async describe() {
            const environment = await evaluateInPage(page, () => ({
                devicePixelRatio: window.devicePixelRatio,
                innerWidth: window.innerWidth,
                innerHeight: window.innerHeight,
                userAgent: navigator.userAgent,
            }));
            const toolbar = v.parse(toolbarSchema, await getWorkspaceToolbarSnapshot(page, { requireVisible: false }).catch(() => ({})));
            return { ...environment, currentPage: toolbar.currentPage ?? null, effectiveZoom: toolbar.effectiveZoom ?? null };
        },
        stop: options.stop,
    };
}

async function requireCommand(page: Page, name: string, args: unknown[]) {
    const result = await callWorkspaceCommand(page, name, args);
    if (!result.called) {
        throw new Error(`The active workspace has no '${name}' command`);
    }
}

/** The shipping Electron app built from this checkout, in a hidden task-owned `electron:run` session. */
export const electronAppUnderTest: IAppUnderTest = {
    name: 'electron',
    async launch(documentPath) {
        const session = await startElectronE2ESession(`baseline-${process.pid}-${Date.now()}`, {
            ...(documentPath ? { initialOpenPaths: [documentPath] } : {}),
        });
        try {
            const electronPid = getSessionInfo(session.name)?.electronPid;
            if (!electronPid) {
                throw new Error(`Session '${session.name}' recorded no Electron PID`);
            }
            const processStartEpochMs = await readProcessStartEpochMs(electronPid);
            const before = Date.now();
            const rendererEpoch = await evaluateInPage(session.page, () => performance.timeOrigin + performance.now());
            const clockOffsetMs = rendererEpoch - (before + Date.now()) / 2;
            await installViewReader(session.page, SAMPLE_LIMIT);
            return createElectronSession({
                page: session.page,
                rootPid: electronPid,
                processStartEpochMs,
                clockOffsetMs,
                stop: () => session.stop(),
            });
        } catch (error) {
            await session.stop().catch(() => {});
            throw error;
        }
    },
};
