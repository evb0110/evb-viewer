import type {IPdfPage} from '@app/types/pdfDocument';
import {beforeAll, beforeEach, describe, expect, it} from 'vitest';
import {mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {PDFDocument, PDFName, PDFString} from 'pdf-lib';
import {dirname, resolve} from 'node:path';
import {delay} from 'es-toolkit/promise';
import {createCanvas, loadImage} from '@napi-rs/canvas';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {
    createLargeScannedFixturePdf,
    createMultiPageTextFixturePdf,
    resolvePathFixtureAvailability,
} from '@tests/e2e/electron/helpers/fixtures';
import type {IElectronE2ESession} from '@tests/e2e/electron/helpers/startElectronE2ESession';
import type {IE2EWindow} from '@tests/e2e/electron/helpers/e2EWindow';
import {
    clickVisibleToolbarButton,
    openDocumentSidebarTab,
    openPdfInApp,
    triggerOpenPathInApp,
} from '@tests/e2e/electron/helpers/viewerCore';
import {
    callWorkspaceCommand,
    getWorkspaceToolbarSnapshot,
    requireWorkspaceCommand,
    waitForWorkspaceToolbarSnapshot,
} from '@tests/e2e/electron/helpers/workspaceExpose';
import type {IPdfRenderTraceEntry} from '@contracts/pdfDiagnostics';
import type {IEvbTestApi} from '@app/types/evbTestApi';
import {enablePdfDiagnosticSession} from '@tests/e2e/electron/helpers/pdfDiagnosticSession';
import {installCommittedSurfaceSampler, stopCommittedSurfaceSampler} from '@tests/e2e/electron/helpers/viewerCommittedSurfaceContract';
import {
    collectPdfVirtualizationSnapshot,
    findMissingVisualFrames,
    findPdfVirtualizationContractViolations,
    waitForAnimationFrames,
    waitForScannedFixturePageIdentity,
    waitForVisibleMountedPdfCanvases,
    wheelPdfViewportAndWaitForSettlement,
} from '@tests/e2e/electron/helpers/viewerVirtualizationContract';
import {getErrorMessage} from '@contracts/getErrorMessage';
import {waitForViewportQuiet} from '@tests/e2e/electron/helpers/viewportPageObservation';
import {clickAsUser, clickFoundAsUser, revealForPointer} from '@tests/e2e/electron/helpers/userInput';
import {startTrustedWheelFling} from '@tests/e2e/electron/helpers/startTrustedWheelFling';

const PAGE_JUMP_PDF_ENV_VAR = 'EVB_E2E_PAGE_JUMP_PDF_PATH';
const PAGE_JUMP_PDF_OVERRIDE = process.env[PAGE_JUMP_PDF_ENV_VAR]?.trim() ?? null;
const GENERATED_PAGE_JUMP_PAGE_COUNT = 431;
const TARGET_PAGE = 100;
const TRACE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-page-100-jump-trace.json');
const NEXT_PREV_TRACE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-next-prev-10-to-7-trace.json');
const RAPID_NEXT_TRACE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-rapid-next-to-21-trace.json');
const CONTINUOUS_SCROLL_TRACE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-continuous-scroll-virtualization-trace.json');
const TRUSTED_FAST_SCROLL_TRACE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-trusted-fast-scroll-trace.json');
const TRUSTED_FAST_SCROLL_FIRST_PAGE_TRACE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-trusted-fast-scroll-first-page-trace.json');
const IN_FLIGHT_SCROLL_TRACE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-in-flight-scroll-trace.json');
const NEXT_FIT_WIDTH_TRACE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-next-fit-width-visual-trace.json');
const LAST_PAGE_TRACE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-last-page-navigation-trace.json');
const PAGED_FIT_HEIGHT_WHEEL_TRACE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-paged-fit-height-wheel-trace.json');
const PAGED_FIT_HEIGHT_BACKWARD_WHEEL_TRACE_OUTPUT_PATH = resolve(
    process.cwd(),
    '.devkit',
    'pdf-paged-fit-height-backward-wheel-trace.json',
);
const FLING_BACKDROP_TRACE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-fling-backdrop-trace.json');
const RAPID_NEXT_SKELETON_TRACE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-rapid-next-skeleton-trace.json');
const CTRL_WHEEL_FIRST_PAGE_TRACE_OUTPUT_PATH = resolve(
    process.cwd(),
    '.devkit',
    'scroll-overhaul',
    'repro-real-app-ctrl-wheel-first-page-authority.json',
);
const CTRL_WHEEL_FIRST_PAGE_FAILURE_OUTPUT_PATH = resolve(
    process.cwd(),
    '.devkit',
    'scroll-overhaul',
    'repro-real-app-ctrl-wheel-first-page-authority-failure.json',
);
const CTRL_WHEEL_FIRST_PAGE_FAILURE_SCREENSHOT_PATH = resolve(
    process.cwd(),
    '.devkit',
    'scroll-overhaul',
    'repro-real-app-ctrl-wheel-first-page-authority-failure.png',
);
interface IVisiblePageState {
    page: number | null;
    renderedClass: boolean;
    hasCanvas: boolean;
    canvasCount: number;
    textSpanCount: number;
    noteCount: number;
    linkOverlayCount: number;
    shapeOverlayCount: number;
    visibleShapeCount: number;
    annotationEditorNodeCount: number;
    skeletonDisplay: string | null;
    rectTop: number;
    rectHeight: number;
    computedVisible: boolean;
    topmost: boolean;
}

interface IPageButtonState {
    label: string;
    disabled: boolean;
    visible: boolean;
}

interface IRapidNavigationProbeWindow {
    __evbTestApi?: IEvbTestApi;
}

interface IBarePageFrame {
    bare: boolean;
    elapsedMs: number;
    page: number | null;
}

interface IBarePageProbe {
    frames: IBarePageFrame[];
    stopped: boolean;
}

interface IBarePageProbeWindow extends Window {
    __evbBarePageProbe?: IBarePageProbe;
}

interface IFlingBackdropFrame {
    misalignment: number | null;
    scrollTop: number;
    visible: boolean;
}

interface IFlingBackdropProbe {
    frames: IFlingBackdropFrame[];
    stopped: boolean;
}

interface IFlingBackdropProbeWindow extends Window {
    __evbFlingBackdropProbe?: IFlingBackdropProbe;
}

interface IMainThreadThrottleWindow extends Window {
    __evbMainThreadThrottle?: {stopped: boolean};
}

interface IBookmarkViewportFrame {
    elapsedMs: number;
    inputElapsedMs: number | null;
    pages: Array<{
        page: number;
        canvasVisible: boolean;
        skeletonVisible: boolean;
        skeletonContentInViewport: boolean;
        skeletonAnimationDelay: string | null;
        skeletonAnimationDuration: string | null;
        visibleElapsedMs: number;
        visibleHeight: number;
    }>;
}

interface IBookmarkViewportProbeWindow extends Window {
    __evbBookmarkViewportProbe?: {
        frames: IBookmarkViewportFrame[];
        inputAtMs: number | null;
        stopped: boolean;
    };
}

function writeTraceArtifact(payload: unknown, outputPath = TRACE_OUTPUT_PATH) {
    mkdirSync(dirname(outputPath), {recursive: true});
    writeFileSync(outputPath, `${JSON.stringify(payload, null, 2)}\n`);
}

async function resolvePageJumpPdfPath() {
    if (PAGE_JUMP_PDF_OVERRIDE) {
        const override = resolvePathFixtureAvailability({
            path: PAGE_JUMP_PDF_OVERRIDE,
            label: 'page-jump PDF override',
            requiredEnvVar: PAGE_JUMP_PDF_ENV_VAR,
        });
        if (!override.path) {
            throw new Error(override.reason);
        }
        return override.path;
    }

    return createLargeScannedFixturePdf(`page-jump-source-${Date.now()}.pdf`, GENERATED_PAGE_JUMP_PAGE_COUNT, 0);
}

async function enableBufferedPdfTrace(session: IElectronE2ESession) {
    await enablePdfDiagnosticSession(session.page, {render: true});
}

async function collectNavigationControlState(session: IElectronE2ESession) {
    return session.page.evaluate(() => ({
        pageControlsText: document.querySelector<HTMLElement>('.page-controls')?.innerText ?? '',
        pageButtons: Array.from(document.querySelectorAll<HTMLButtonElement>('.page-controls button[aria-label]')).map(
            (button): IPageButtonState => {
                const rect = button.getBoundingClientRect();
                const style = window.getComputedStyle(button);
                return {
                    label: button.getAttribute('aria-label') ?? '',
                    disabled: button.disabled,
                    visible: rect.width > 0 && rect.height > 0 && style.display !== 'none' && style.visibility !== 'hidden',
                };
            },
        ),
    }));
}

async function collectVisiblePageState(session: IElectronE2ESession) {
    return session.page.evaluate(() => {
        const activeHost =
            document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]') ??
            document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
        const viewport = activeHost?.querySelector<HTMLElement>('.pdf-viewer-viewport, .pdfViewer, #pdf-viewer') ?? null;
        if (!activeHost || !viewport) {
            return [];
        }
        const viewportRect = viewport?.getBoundingClientRect() ?? {
            left: 0,
            right: window.innerWidth,
            top: 0,
            bottom: window.innerHeight,
        };
        return Array.from(activeHost.querySelectorAll<HTMLElement>('.page_container'))
            .filter((container) => {
                const rect = container.getBoundingClientRect();
                return (
                    rect.bottom > viewportRect.top &&
                    rect.top < viewportRect.bottom &&
                    rect.right > viewportRect.left &&
                    rect.left < viewportRect.right
                );
            })
            .map((container): IVisiblePageState => {
                const rect = container.getBoundingClientRect();
                const skeleton = container.querySelector<HTMLElement>('.document-page-skeleton');
                const style = window.getComputedStyle(container);
                const intersectionLeft = Math.max(viewportRect.left, rect.left);
                const intersectionRight = Math.min(viewportRect.right, rect.right);
                const intersectionTop = Math.max(viewportRect.top, rect.top);
                const intersectionBottom = Math.min(viewportRect.bottom, rect.bottom);
                const topmost =
                    intersectionRight > intersectionLeft && intersectionBottom > intersectionTop
                        ? document.elementFromPoint(
                              intersectionLeft + (intersectionRight - intersectionLeft) / 2,
                              intersectionTop + (intersectionBottom - intersectionTop) / 2,
                          )
                        : null;
                return {
                    page: Number(container.dataset.page) || null,
                    renderedClass: container.classList.contains('page_container--rendered'),
                    hasCanvas: Boolean(container.querySelector('.page_canvas canvas')),
                    canvasCount: container.querySelectorAll('.page_canvas canvas').length,
                    textSpanCount: container.querySelectorAll('.text-layer span, .textLayer span').length,
                    noteCount: container.querySelectorAll('.pdf-annotation-editor-note').length,
                    linkOverlayCount: container.querySelectorAll('.annotation-layer .linkAnnotation a').length,
                    shapeOverlayCount: container.querySelectorAll('.pdf-shape-overlay').length,
                    visibleShapeCount: container.querySelectorAll('.pdf-shape-overlay > g:not(.is-drawing)').length,
                    annotationEditorNodeCount: container.querySelectorAll('.annotationEditorLayer *, .annotation-editor-layer *').length,
                    skeletonDisplay: skeleton?.style.display ?? null,
                    rectTop: rect.top,
                    rectHeight: rect.height,
                    computedVisible: style.display !== 'none' && style.visibility !== 'hidden' && Number(style.opacity || '1') > 0,
                    topmost: topmost?.closest('.page_container') === container,
                };
            })
            .filter((page) => page.computedVisible);
    });
}

async function collectVirtualScrollGeometry(session: IElectronE2ESession, targetPage: number) {
    return session.page.evaluate((pageNumber) => {
        const viewport = document.querySelector<HTMLElement>('.pdf-viewer-viewport, .pdfViewer, #pdf-viewer');
        const target = document.querySelector<HTMLElement>(`.page_container[data-page="${pageNumber}"]`);
        const targetRect = target?.getBoundingClientRect() ?? null;
        return {
            viewport: viewport
                ? {
                      clientHeight: viewport.clientHeight,
                      scrollHeight: viewport.scrollHeight,
                      scrollTop: viewport.scrollTop,
                  }
                : null,
            target: targetRect
                ? {
                      offsetTop: target?.offsetTop ?? null,
                      rectHeight: targetRect.height,
                      rectTop: targetRect.top,
                  }
                : null,
            spacers: Array.from(document.querySelectorAll<HTMLElement>('.pdf-viewer-virtual-spacer')).map((spacer) => {
                const rect = spacer.getBoundingClientRect();
                return {
                    computedHeight: window.getComputedStyle(spacer).height,
                    inlineHeight: spacer.style.height,
                    offsetHeight: spacer.offsetHeight,
                    rectHeight: rect.height,
                };
            }),
        };
    }, targetPage);
}

async function collectConsecutivePageGaps(session: IElectronE2ESession) {
    return session.page.evaluate(() => {
        const pages = Array.from(document.querySelectorAll<HTMLElement>('#pdf-viewer .page_container:not(.page_container--buffered)'))
            .map((element) => {
                const rect = element.getBoundingClientRect();
                return {
                    bottom: rect.bottom,
                    page: Number(element.dataset.page),
                    top: rect.top,
                };
            })
            .filter((page) => Number.isSafeInteger(page.page))
            .sort((left, right) => left.page - right.page);
        return pages.slice(1).flatMap((page, index) => {
            const previous = pages[index]!;
            return page.page === previous.page + 1
                ? [
                      {
                          fromPage: previous.page,
                          gap: page.top - previous.bottom,
                          toPage: page.page,
                      },
                  ]
                : [];
        });
    });
}

async function collectCommittedCanvasQuality(session: IElectronE2ESession, pageNumber: number, marker?: string) {
    return session.page.evaluate(
        (input) => {
            const page = document.querySelector<HTMLElement>(`#pdf-viewer .page_container[data-page="${String(input.pageNumber)}"]`);
            const canvas = page?.querySelector<HTMLCanvasElement>('.page_canvas canvas') ?? null;
            if (!page || !canvas) {
                return null;
            }
            if (input.marker) {
                canvas.dataset.e2eCommittedCanvasMarker = input.marker;
            }
            const rect = canvas.getBoundingClientRect();
            const context = canvas.getContext('2d');
            let luminanceVariance = 0;
            if (context && canvas.width > 0 && canvas.height > 0) {
                const samples: number[] = [];
                for (let row = 1; row <= 8; row += 1) {
                    for (let column = 1; column <= 8; column += 1) {
                        const x = Math.min(canvas.width - 1, Math.round((canvas.width * column) / 9));
                        const y = Math.min(canvas.height - 1, Math.round((canvas.height * row) / 9));
                        const pixel = context.getImageData(x, y, 1, 1).data;
                        samples.push(pixel[0]! * 0.2126 + pixel[1]! * 0.7152 + pixel[2]! * 0.0722);
                    }
                }
                const mean = samples.reduce((sum, value) => sum + value, 0) / samples.length;
                luminanceVariance = samples.reduce((sum, value) => sum + (value - mean) ** 2, 0) / samples.length;
            }
            return {
                backingHeight: canvas.height,
                backingScaleX: rect.width > 0 ? canvas.width / rect.width : 0,
                backingScaleY: rect.height > 0 ? canvas.height / rect.height : 0,
                backingWidth: canvas.width,
                cssHeight: rect.height,
                cssWidth: rect.width,
                luminanceVariance,
                marker: canvas.dataset.e2eCommittedCanvasMarker ?? '',
                rendered: page.classList.contains('page_container--rendered'),
                skeletonVisible: Array.from(page.querySelectorAll<HTMLElement>('.document-page-skeleton')).some(
                    (skeleton) => window.getComputedStyle(skeleton).display !== 'none',
                ),
            };
        },
        {
            marker,
            pageNumber,
        },
    );
}

async function collectTrace(session: IElectronE2ESession) {
    return session.page.evaluate(() => {
        const traceWindow = window as IE2EWindow & {__getPdfRenderTrace?: () => IPdfRenderTraceEntry[]};
        return traceWindow.__getPdfRenderTrace?.() ?? [];
    });
}

async function collectRapidNavigationDebug(session: IElectronE2ESession) {
    return session.page.evaluate(() => {
        const probeWindow = window as Window & IRapidNavigationProbeWindow;
        return {
            activeToolbarSnapshot: probeWindow.__evbTestApi?.getActiveToolbarSnapshot?.() ?? null,
            toolbarPrimaryTexts: Array.from(document.querySelectorAll<HTMLElement>('.page-controls-current-primary')).map(
                (element) => element.textContent?.trim() ?? '',
            ),
            workspaceDebugState: probeWindow.__evbTestApi?.collectWorkspaceDebugState?.() ?? null,
        };
    });
}

async function collectRapidNavigationFrameSamples(session: IElectronE2ESession, durationMs = 1_000) {
    return session.page.evaluate(async (duration) => {
        const samples: unknown[] = [];
        const startedAt = performance.now();
        const collectPage = (activeHost: HTMLElement, pageNumber: number) => {
            const page = activeHost.querySelector<HTMLElement>(`.page_container[data-page="${String(pageNumber)}"]`);
            const rect = page?.getBoundingClientRect() ?? null;
            const canvas = page?.querySelector<HTMLCanvasElement>('.page_canvas canvas') ?? null;
            return {
                buffered: page?.classList.contains('page_container--buffered') ?? false,
                canvasHeight: canvas?.height ?? 0,
                canvasMounted: Boolean(canvas?.isConnected),
                canvasWidth: canvas?.width ?? 0,
                rect: rect
                    ? {
                          bottom: rect.bottom,
                          height: rect.height,
                          top: rect.top,
                      }
                    : null,
                rendered: page?.classList.contains('page_container--rendered') ?? false,
            };
        };
        while (performance.now() - startedAt < duration) {
            await new Promise<void>((resolve) => window.requestAnimationFrame(() => resolve()));
            const activeHost =
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]') ??
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const viewport = activeHost?.querySelector<HTMLElement>('#pdf-viewer') ?? null;
            const chassis = viewport?.closest<HTMLElement>('.document-viewer-chassis') ?? null;
            samples.push({
                chassis: chassis
                    ? {
                          committedPage: Number(chassis.dataset.viewportCommittedPage) || null,
                          lifecycle: chassis.dataset.viewportLifecycle ?? null,
                          requestedPage: Number(chassis.dataset.viewportRequestedPage) || null,
                          stagedRenderPage: Number(chassis.dataset.viewportStagedRenderPage) || null,
                          stagedViewportPage: Number(chassis.dataset.viewportStagedViewportPage) || null,
                          visualPage: Number(chassis.dataset.viewportVisualPage) || null,
                          visualPresentation: chassis.dataset.viewportVisualPresentation ?? null,
                      }
                    : null,
                elapsedMs: Math.round(performance.now() - startedAt),
                page20: activeHost ? collectPage(activeHost, 20) : null,
                page21: activeHost ? collectPage(activeHost, 21) : null,
                toolbarPage: (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.currentPage ?? null,
                viewport: viewport
                    ? {
                          clientHeight: viewport.clientHeight,
                          rect: {
                              bottom: viewport.getBoundingClientRect().bottom,
                              top: viewport.getBoundingClientRect().top,
                          },
                          scrollHeight: viewport.scrollHeight,
                          scrollTop: viewport.scrollTop,
                      }
                    : null,
            });
        }
        return samples;
    }, durationMs);
}

async function clickPageNavigationButton(session: IElectronE2ESession, label: string) {
    await clickFoundAsUser(
        session.page,
        (targetLabel: string) =>
            Array.from(document.querySelectorAll<HTMLButtonElement>('.page-controls button[aria-label]')).find((candidate) => {
                const ariaLabel = candidate.getAttribute('aria-label')?.trim() ?? '';
                const rect = candidate.getBoundingClientRect();
                const style = window.getComputedStyle(candidate);
                return (
                    (ariaLabel === targetLabel || ariaLabel.startsWith(`${targetLabel} (`)) &&
                    !candidate.disabled &&
                    candidate.getAttribute('aria-disabled') !== 'true' &&
                    rect.width > 8 &&
                    rect.height > 8 &&
                    style.display !== 'none' &&
                    style.visibility !== 'hidden' &&
                    Number(style.opacity || '1') > 0
                );
            }),
        label,
        {
            description: `page navigation button ${label}`,
            timeoutMs: 12_000,
        },
    );
}

async function clickVisibleButtonByAriaLabel(session: IElectronE2ESession, selector: string, label: string) {
    await clickFoundAsUser(
        session.page,
        (query: {selector: string; label: string}) =>
            Array.from(document.querySelectorAll<HTMLButtonElement>(query.selector)).find((candidate) => {
                const rect = candidate.getBoundingClientRect();
                const style = window.getComputedStyle(candidate);
                return (
                    candidate.getAttribute('aria-label') === query.label &&
                    !candidate.disabled &&
                    rect.width > 8 &&
                    rect.height > 8 &&
                    style.display !== 'none' &&
                    style.visibility !== 'hidden'
                );
            }),
        {
            selector,
            label,
        },
        {
            description: `visible ${label} button`,
            timeoutMs: 15_000,
        },
    );
}

async function waitForToolbarCurrentPage(session: IElectronE2ESession, pageNumber: number) {
    await session.page.waitForFunction(
        (targetPageNumber: number) => {
            const toolbarPage = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.currentPage;
            if (toolbarPage === targetPageNumber) {
                return true;
            }
            const isVisibleElement = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 8 && rect.height > 8;
            };
            return Array.from(document.querySelectorAll<HTMLElement>('.page-controls-current-primary')).some((element) => {
                const controls = element.closest<HTMLElement>('.page-controls');
                return element.textContent?.trim() === String(targetPageNumber) && isVisibleElement(controls ?? element);
            });
        },
        {timeout: 10_000},
        pageNumber,
    );
}

/**
 * Waits until a page visibly shows completed rendering: its canvas painted, in
 * the viewport and topmost. With `orFeedback`, a visible error alert with text
 * also counts, judged by the same viewport and visibility tests. A loading
 * skeleton never counts: it is not an outcome. Resolves with what was shown, or null on timeout.
 */
async function waitForVisiblePageOutcome(
    session: IElectronE2ESession,
    pageNumber: number,
    timeout: number,
    orFeedback: boolean,
): Promise<{
    feedback: string;
    text?: string;
} | null> {
    return session.page
        .waitForFunction(
            (
                targetPageNumber: number,
                acceptFeedback: boolean,
            ):
                | {
                      feedback: string;
                      text?: string;
                  }
                | false => {
                const viewer = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active .workspace-host[data-workspace-active="true"] #pdf-viewer',
                );
                const container = viewer?.querySelector<HTMLElement>(`.page_container[data-page="${targetPageNumber}"]`) ?? null;
                const viewerRect = viewer?.getBoundingClientRect();
                const rect = container?.getBoundingClientRect();
                if (!viewer || !viewerRect || !container || !rect) {
                    return false;
                }
                const left = Math.max(viewerRect.left, rect.left);
                const right = Math.min(viewerRect.right, rect.right);
                const top = Math.max(viewerRect.top, rect.top);
                const bottom = Math.min(viewerRect.bottom, rect.bottom);
                if (right <= left || bottom <= top) {
                    return false;
                }
                const topmost = document.elementFromPoint(left + (right - left) / 2, top + (bottom - top) / 2);
                if (window.getComputedStyle(container).visibility === 'hidden' || topmost?.closest('.page_container') !== container) {
                    return false;
                }
                const isShown = (element: Element | null | undefined) => {
                    if (!element) {
                        return false;
                    }
                    const elementRect = element.getBoundingClientRect();
                    const style = window.getComputedStyle(element);
                    return (
                        elementRect.width > 0 &&
                        elementRect.height > 0 &&
                        style.display !== 'none' &&
                        style.visibility !== 'hidden' &&
                        Math.min(viewerRect.right, elementRect.right) > Math.max(viewerRect.left, elementRect.left) &&
                        Math.min(viewerRect.bottom, elementRect.bottom) > Math.max(viewerRect.top, elementRect.top)
                    );
                };
                const canvas = container.querySelector<HTMLCanvasElement>('.page_canvas canvas');
                if (
                    canvas &&
                    container.classList.contains('page_container--rendered') &&
                    canvas.width > 0 &&
                    canvas.height > 0 &&
                    !container.classList.contains('page_container--buffered')
                ) {
                    return {feedback: 'rendered'};
                }
                if (!acceptFeedback) {
                    return false;
                }
                const alert = container.querySelector<HTMLElement>('[role="alert"]');
                if (isShown(alert) && alert?.textContent?.trim()) {
                    return {
                        feedback: 'error',
                        text: alert.textContent.trim(),
                    };
                }
                return false;
            },
            {timeout},
            pageNumber,
            orFeedback,
        )
        .then(
            async (
                handle,
            ): Promise<{
                feedback: string;
                text?: string;
            } | null> => (await handle.jsonValue()) || null,
            () => null,
        );
}

async function waitForVisiblePageCanvas(session: IElectronE2ESession, pageNumber: number, timeout = 10_000) {
    return (await waitForVisiblePageOutcome(session, pageNumber, timeout, false)) !== null;
}

// Tests in a suite share one viewer. A test that changes the layout puts it back,
// so the next one does not inherit a facing spread, a fit mode or the sidebar.
async function restoreViewerLayout(session: IElectronE2ESession, toolbar: Awaited<ReturnType<typeof getWorkspaceToolbarSnapshot>>) {
    if (!toolbar) {
        return;
    }
    await requireWorkspaceCommand(
        session.page,
        toolbar.viewMode === 'facing'
            ? 'handleViewModeFacing'
            : toolbar.viewMode === 'facing-first-single'
              ? 'handleViewModeFacingFirstSingle'
              : 'handleViewModeSingle',
    );
    if (toolbar.zoomMode === 'fit-width') {
        await requireWorkspaceCommand(session.page, 'handleFitWidth');
    } else if (toolbar.zoomMode === 'fit-height') {
        await requireWorkspaceCommand(session.page, 'handleFitHeight');
    } else {
        await requireWorkspaceCommand(session.page, 'setCustomZoomFromDisplay', [toolbar.zoom]);
    }
    const current = await getWorkspaceToolbarSnapshot(session.page);
    if (current && current.showSidebar !== toolbar.showSidebar) {
        await requireWorkspaceCommand(session.page, 'handleToggleSidebar');
    }
}

// Waits until a fit change has re-anchored the viewport. The toolbar reports the
// new fit mode at once, while the chassis still moves the viewport to the anchor.
async function waitForSettledViewport(session: IElectronE2ESession, pageNumber: number) {
    await session.page.waitForFunction(
        (targetPageNumber: number) => {
            const chassis = document.querySelector<HTMLElement>('.document-viewer-chassis');
            const toolbarPage = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.currentPage;
            return (
                chassis?.dataset.chassisResizing === 'false' &&
                chassis.dataset.viewportLifecycle === 'ready' &&
                toolbarPage === targetPageNumber
            );
        },
        {timeout: 15_000},
        pageNumber,
    );
}

async function setFitWidthAndWaitForPage(session: IElectronE2ESession, pageNumber: number) {
    await requireWorkspaceCommand(session.page, 'handleViewModeSingle');
    await jumpToPageAndWaitForCanvas(session, pageNumber);
    await requireWorkspaceCommand(session.page, 'handleFitWidth');
    await session.page.waitForFunction(
        () => (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.zoomMode === 'fit-width',
        {timeout: 15_000},
    );
    await waitForVisiblePageCanvas(session, pageNumber, 15_000);
    await waitForAnimationFrames(session.page, 10);
}

// Slows the renderer main thread by `rate`, as Emulation.setCPUThrottlingRate
// does, without its signals. Chromium's Linux throttler interrupts the main
// thread with SIGUSR2 every few hundred microseconds. Where a pending signal
// makes shmem fallocate undo its work (Linux 6.8), the shared memory for a
// page-sized canvas is never allocated and the renderer hangs (#908). Here each
// slice spins `rate - 1` times as long as the page ran since the previous
// slice, and yields between slices so input and CDP calls still run.
async function throttleRendererMainThread(session: IElectronE2ESession, rate: number) {
    await session.page.evaluate((throttleRate: number) => {
        const throttle = {stopped: false};
        (window as IMainThreadThrottleWindow).__evbMainThreadThrottle = throttle;
        const channel = new MessageChannel();
        let debtMs = 0;
        let sliceEnd = performance.now();
        channel.port1.onmessage = () => {
            if (throttle.stopped) {
                channel.port1.close();
                return;
            }
            const sliceStart = performance.now();
            debtMs += (sliceStart - sliceEnd) * (throttleRate - 1);
            const spinUntil = sliceStart + Math.min(debtMs, 20);
            while (performance.now() < spinUntil) {
                // Occupy the main thread for this slice.
            }
            sliceEnd = performance.now();
            debtMs = Math.max(0, debtMs - (sliceEnd - sliceStart));
            channel.port2.postMessage(null);
        };
        channel.port2.postMessage(null);
    }, rate);
    return async () => {
        await session.page.evaluate(() => {
            const throttleWindow = window as IMainThreadThrottleWindow;
            if (throttleWindow.__evbMainThreadThrottle) {
                throttleWindow.__evbMainThreadThrottle.stopped = true;
            }
            delete throttleWindow.__evbMainThreadThrottle;
        });
    };
}

async function jumpToPageAndWaitForCanvas(session: IElectronE2ESession, pageNumber: number) {
    await session.page.waitForFunction(() => Boolean(document.querySelector('#pdf-viewer')), {timeout: 15_000});

    const workspaceJump = await callWorkspaceCommand(session.page, 'handleGoToPage', [pageNumber]);

    if (workspaceJump.called) {
        const canvasMounted = await waitForVisiblePageCanvas(session, pageNumber, 8_000);
        if (canvasMounted) {
            return;
        }
    }

    await callWorkspaceCommand(session.page, 'handleGoToPage', [pageNumber]);

    const canvasMounted = await waitForVisiblePageCanvas(session, pageNumber, 8_000);

    if (canvasMounted) {
        return;
    }

    await clickAsUser(session.page, '.page-controls-display');
    await clickAsUser(session.page, '.page-controls-inline-input', {count: 3});
    await session.page.keyboard.type(String(pageNumber));
    await session.page.keyboard.press('Enter');

    await delay(1_000);
}

describe('Electron E2E - bookmark destination viewport presentation', () => {
    const sessions = createElectronE2ESessionFixture({
        sessionName: () => `e2e-bookmark-destination-viewport-${Date.now()}`,
        timeoutMs: 180_000,
    });

    // R2 and the owner's fast-jump report: a deliberate jump presents the whole
    // destination viewport. A ready target must not leave its visible neighbor
    // flashing a loading skeleton for a render that completes immediately.
    it('does not flash the following page skeleton during fast trusted bookmark jumps', async () => {
        const session = sessions.getSession();
        const destinations = [8, 16, 24];
        const pdfPath = await createLargeScannedFixturePdf(`bookmark-destination-viewport-${Date.now()}.pdf`, 32, 0);
        const pdf = await PDFDocument.load(readFileSync(pdfPath));
        const outlines = pdf.context.nextRef();
        const refs = destinations.map(() => pdf.context.nextRef());
        destinations.forEach((pageNumber, index) => {
            pdf.context.assign(
                refs[index]!,
                pdf.context.obj({
                    Title: PDFString.of(`Destination ${pageNumber}`),
                    Parent: outlines,
                    Dest: [pdf.getPage(pageNumber - 1).ref, PDFName.of('XYZ'), null, null, null],
                    ...(index > 0 ? {Prev: refs[index - 1]} : {}),
                    ...(index + 1 < refs.length ? {Next: refs[index + 1]} : {}),
                }),
            );
        });
        pdf.context.assign(
            outlines,
            pdf.context.obj({
                Type: PDFName.of('Outlines'),
                First: refs[0],
                Last: refs.at(-1),
                Count: refs.length,
            }),
        );
        pdf.catalog.set(PDFName.of('Outlines'), outlines);
        writeFileSync(pdfPath, await pdf.save());

        const originalViewport = await session.page.evaluate(() => ({
            width: innerWidth,
            height: innerHeight,
        }));
        const revealPolicy = await session.page.evaluate(() => {
            const style = getComputedStyle(document.documentElement);
            const milliseconds = (property: string) => {
                const value = style.getPropertyValue(property).trim();
                return Number.parseFloat(value) * (value.endsWith('ms') ? 1 : 1000);
            };
            return {
                delayMs: milliseconds('--app-document-page-skeleton-reveal-delay'),
                durationMs: milliseconds('--app-document-page-skeleton-reveal-duration'),
            };
        });
        expect(revealPolicy.delayMs).toBeGreaterThan(0);
        expect(revealPolicy.durationMs).toBeGreaterThan(0);
        const jumps: Array<{
            target: number;
            frames: IBookmarkViewportFrame[];
        }> = [];
        try {
            await session.command('windowResize', [1100, 850]);
            await openPdfInApp(session.page, pdfPath);
            await requireWorkspaceCommand(session.page, 'handleViewModeSingle');
            if ((await getWorkspaceToolbarSnapshot(session.page))?.continuousScroll === false) {
                await requireWorkspaceCommand(session.page, 'handleToggleContinuousScroll');
            }
            await requireWorkspaceCommand(session.page, 'setCustomZoomFromDisplay', [0.6]);
            await openDocumentSidebarTab(session.page, 'Bookmarks');
            expect(await waitForVisiblePageCanvas(session, 1, 15_000)).toBe(true);
            await waitForViewportQuiet(session.page);

            for (const target of destinations) {
                // Begin before trusted input, so the first destination frame is
                // observed rather than only inspecting the settled canvases.
                await session.page.evaluate(() => {
                    const probe = {
                        frames: [] as IBookmarkViewportFrame[],
                        inputAtMs: null as number | null,
                        stopped: false,
                    };
                    (window as IBookmarkViewportProbeWindow).__evbBookmarkViewportProbe = probe;
                    document.addEventListener(
                        'pointerdown',
                        (event) => {
                            if (event.isTrusted) {
                                probe.inputAtMs = event.timeStamp;
                            }
                        },
                        {
                            once: true,
                            capture: true,
                        },
                    );
                    const startedAt = performance.now();
                    const firstVisibleAt = new Map<number, number>();
                    const sample = () => {
                        if (probe.stopped) {
                            return;
                        }
                        const viewport = document.querySelector<HTMLElement>(
                            '.editor-pane.is-active .workspace-host[data-workspace-active="true"] #pdf-viewer',
                        );
                        const bounds = viewport?.getBoundingClientRect();
                        if (viewport && bounds) {
                            const intersectsViewport = (element: Element) => {
                                const rect = element.getBoundingClientRect();
                                return (
                                    rect.width > 0 &&
                                    rect.height > 0 &&
                                    rect.bottom > bounds.top &&
                                    rect.top < bounds.bottom &&
                                    rect.right > bounds.left &&
                                    rect.left < bounds.right
                                );
                            };
                            const isPainted = (element: Element) =>
                                element.checkVisibility({
                                    opacityProperty: true,
                                    visibilityProperty: true,
                                }) && intersectsViewport(element);
                            probe.frames.push({
                                elapsedMs: performance.now() - startedAt,
                                inputElapsedMs: probe.inputAtMs === null ? null : performance.now() - probe.inputAtMs,
                                pages: Array.from(viewport.querySelectorAll<HTMLElement>('.page_container:not(.page_container--buffered)'))
                                    .filter(isPainted)
                                    .map((page) => {
                                        const rect = page.getBoundingClientRect();
                                        const pageNumber = Number(page.dataset.page);
                                        if (!firstVisibleAt.has(pageNumber)) {
                                            firstVisibleAt.set(pageNumber, performance.now());
                                        }
                                        const skeletons = Array.from(page.querySelectorAll<HTMLElement>('.document-page-skeleton'));
                                        // A white padding sliver is page paper, not
                                        // perceived loading ink. Count actual bars,
                                        // clipped by their skeleton's overflow box.
                                        const skeletonBars = skeletons.flatMap((skeleton) => {
                                            const clip = skeleton.getBoundingClientRect();
                                            return Array.from(
                                                skeleton.querySelectorAll<HTMLElement>(
                                                    '.title-line, .subtitle-line, .line, .formula, .formula-inline',
                                                ),
                                            ).filter((bar) => {
                                                const rect = bar.getBoundingClientRect();
                                                return (
                                                    Math.min(rect.bottom, clip.bottom, bounds.bottom) >
                                                        Math.max(rect.top, clip.top, bounds.top) &&
                                                    Math.min(rect.right, clip.right, bounds.right) >
                                                        Math.max(rect.left, clip.left, bounds.left)
                                                );
                                            });
                                        });
                                        const skeletonStyle = skeletons[0] ? getComputedStyle(skeletons[0]) : null;
                                        return {
                                            page: pageNumber,
                                            canvasVisible: Array.from(page.querySelectorAll<HTMLCanvasElement>('.page_canvas canvas')).some(
                                                (canvas) => canvas.width > 0 && canvas.height > 0 && isPainted(canvas),
                                            ),
                                            skeletonVisible: skeletonBars.some(isPainted),
                                            skeletonContentInViewport: skeletonBars.length > 0,
                                            skeletonAnimationDelay: skeletonStyle?.animationDelay ?? null,
                                            skeletonAnimationDuration: skeletonStyle?.animationDuration ?? null,
                                            visibleElapsedMs: performance.now() - firstVisibleAt.get(pageNumber)!,
                                            visibleHeight: Math.min(rect.bottom, bounds.bottom) - Math.max(rect.top, bounds.top),
                                        };
                                    }),
                            });
                        }
                        requestAnimationFrame(sample);
                    };
                    requestAnimationFrame(sample);
                });
                await clickFoundAsUser(
                    session.page,
                    (title: string) =>
                        Array.from(document.querySelectorAll<HTMLElement>('.document-bookmark-item__row')).find(
                            (row) => row.textContent?.trim() === title,
                        ),
                    `Destination ${target}`,
                    {description: `Navigate to bookmark on page ${target}`},
                );
                await waitForToolbarCurrentPage(session, target);
                await waitForScannedFixturePageIdentity(session.page, target);
                await waitForScannedFixturePageIdentity(session.page, target + 1);
                await waitForAnimationFrames(session.page, 5);
                const frames = await session.page.evaluate(() => {
                    const probe = (window as IBookmarkViewportProbeWindow).__evbBookmarkViewportProbe;
                    if (!probe) {
                        throw new Error('Bookmark destination frame sampler is missing');
                    }
                    probe.stopped = true;
                    return probe.frames;
                });
                jumps.push({
                    target,
                    frames,
                });
            }

            writeTraceArtifact(
                {
                    pdfPath,
                    revealPolicy,
                    jumps,
                },
                resolve('.devkit/adjacent-skeleton/fast-bookmark-frames.json'),
            );
            for (const {target, frames} of jumps) {
                const destinationFrames = frames.filter((frame) => frame.pages.some((page) => page.page === target));
                const visibleNeighbors = destinationFrames.flatMap((frame) => frame.pages.filter((page) => page.page === target + 1));
                expect(destinationFrames.length, `No destination frames captured for page ${target}`).toBeGreaterThan(3);
                expect(
                    visibleNeighbors.some((page) => page.visibleHeight >= 100),
                    `Following page ${target + 1} must be on screen`,
                ).toBe(true);
                expect(
                    visibleNeighbors.some((page) => page.canvasVisible),
                    `Following page ${target + 1} must actually paint`,
                ).toBe(true);
                const skeletonFrames = destinationFrames.filter((frame) => frame.pages.some((page) => page.skeletonVisible));
                const prematureSkeletonFrames = skeletonFrames.filter(
                    (frame) => frame.inputElapsedMs !== null && frame.inputElapsedMs < revealPolicy.delayMs,
                );
                expect(prematureSkeletonFrames, `Skeleton revealed before the CSS grace interval on jump to ${target}`).toEqual([]);
                const paintedCohort = destinationFrames.find((frame) =>
                    [target, target + 1].every((pageNumber) => frame.pages.some((page) => page.page === pageNumber && page.canvasVisible)),
                );
                expect(paintedCohort, `Destination viewport ${target}/${target + 1} must actually paint`).toBeDefined();
                expect(paintedCohort!.inputElapsedMs, 'Destination paint must follow trusted input').not.toBeNull();
                if (paintedCohort!.inputElapsedMs! < revealPolicy.delayMs) {
                    expect(skeletonFrames, `Visible skeleton during fast bookmark jump to ${target}`).toEqual([]);
                }
                // Slow CI must still exercise an outcome: once an on-screen
                // unresolved page has exhausted both delay and fade, it gives
                // loading feedback. First observed visibility is a conservative
                // mount bound, so scheduler delays cannot make this early.
                const missingSlowFeedback = destinationFrames.flatMap((frame) =>
                    frame.pages.filter(
                        (page) =>
                            !page.canvasVisible &&
                            page.skeletonContentInViewport &&
                            !page.skeletonVisible &&
                            page.visibleElapsedMs >= revealPolicy.delayMs + revealPolicy.durationMs,
                    ),
                );
                expect(missingSlowFeedback, `Unresolved viewport pages must show loading feedback on jump to ${target}`).toEqual([]);
            }
        } finally {
            await session.page
                .evaluate(() => {
                    const probe = (window as IBookmarkViewportProbeWindow).__evbBookmarkViewportProbe;
                    if (probe) {
                        probe.stopped = true;
                    }
                    delete (window as IBookmarkViewportProbeWindow).__evbBookmarkViewportProbe;
                })
                .catch(() => undefined);
            await session.command('windowResize', [originalViewport.width, originalViewport.height]);
        }
    }, 90_000);
});

describe('Electron E2E - paged fit-height backward wheel regression', () => {
    let pdfPath: string | null = null;
    const sessionFixture = createElectronE2ESessionFixture({
        restartBeforeEach: false,
        sessionName: () => `e2e-pdf-paged-fit-height-backward-${Date.now()}`,
        timeoutMs: 180_000,
    });

    beforeAll(async () => {
        const session = sessionFixture.getSession();
        pdfPath = await resolvePageJumpPdfPath();
        await enableBufferedPdfTrace(session);
        await openPdfInApp(session.page, pdfPath, 45_000);
    }, 90_000);

    it('turns back onto the end of a tall previous page with the mouse wheel', async () => {
        const session = sessionFixture.getSession();
        await setFitWidthAndWaitForPage(session, 4);
        if ((await getWorkspaceToolbarSnapshot(session.page))?.continuousScroll !== false) {
            await requireWorkspaceCommand(session.page, 'handleToggleContinuousScroll');
        }
        await session.page.waitForFunction(
            () => (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.continuousScroll === false,
            {timeout: 15_000},
        );
        await waitForSettledViewport(session, 4);
        const readPage = (pageNumber: number) =>
            session.page.evaluate((target: number) => {
                const viewer = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active .workspace-host[data-workspace-active="true"] #pdf-viewer',
                );
                const page = viewer?.querySelector<HTMLElement>(`.page_container[data-page="${String(target)}"]`);
                if (!viewer || !page) {
                    return null;
                }
                const viewerRect = viewer.getBoundingClientRect();
                const pageRect = page.getBoundingClientRect();
                return {
                    pageTop: pageRect.top - viewerRect.top,
                    pageBottom: pageRect.bottom - viewerRect.top,
                    viewportHeight: viewer.clientHeight,
                    x: Math.round(viewerRect.left + viewerRect.width / 2),
                    y: Math.round(viewerRect.top + viewerRect.height / 2),
                };
            }, pageNumber);
        const start = await readPage(4);
        if (!start) {
            throw new Error('Page 4 is not mounted');
        }
        expect(start.pageBottom - start.pageTop, JSON.stringify(start)).toBeGreaterThan(start.viewportHeight);
        await session.page.mouse.move(start.x, start.y);
        for (let attempt = 0; attempt < 5 && (await getWorkspaceToolbarSnapshot(session.page))?.currentPage !== 3; attempt += 1) {
            await session.page.mouse.wheel({deltaY: -180});
            await delay(300);
        }
        await waitForToolbarCurrentPage(session, 3);
        await waitForSettledViewport(session, 3);
        await waitForAnimationFrames(session.page, 10);
        const landed = await readPage(3);
        // Turning back continues from the end of page 3, not from its top.
        expect(
            landed,
            JSON.stringify({
                start,
                landed,
            }),
        ).not.toBeNull();
        expect(
            landed!.pageTop,
            JSON.stringify({
                start,
                landed,
            }),
        ).toBeLessThan(0);
        expect(
            Math.abs(landed!.pageBottom - landed!.viewportHeight),
            JSON.stringify({
                start,
                landed,
            }),
        ).toBeLessThanOrEqual(40);
        // The next test in this suite starts from page 1.
        await jumpToPageAndWaitForCanvas(session, 1);
    }, 90_000);

    it('flips by exactly one page on a small mouse wheel scroll in non-continuous fit-height mode', async () => {
        const session = sessionFixture.getSession();
        if (!pdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }
        const readRenderedPage = () =>
            session.page.evaluate(() => {
                const viewport = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active .workspace-host[data-workspace-active="true"] #pdf-viewer',
                );
                const toolbarInput = document.querySelector<HTMLInputElement>(
                    '.editor-pane.is-active .workspace-host[data-workspace-active="true"] input[aria-label="Page number"], .toolbar-page-input input, input[data-testid="page-number-input"]',
                );
                const toolbar = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.() ?? null;
                const viewportRect = viewport?.getBoundingClientRect() ?? null;
                const visiblePages = Array.from(
                    viewport?.querySelectorAll<HTMLElement>('.page_container:not(.page_container--buffered)') ?? [],
                )
                    .filter((page) => {
                        if (!viewportRect) {
                            return false;
                        }
                        const rect = page.getBoundingClientRect();
                        return rect.bottom > viewportRect.top && rect.top < viewportRect.bottom;
                    })
                    .map((page) => Number(page.dataset.page));
                return {
                    toolbarPage: toolbar?.currentPage ?? null,
                    toolbarInputValue: toolbarInput?.value ?? null,
                    visiblePages,
                };
            });

        await jumpToPageAndWaitForCanvas(session, 1);
        const initialToolbar = await getWorkspaceToolbarSnapshot(session.page);
        if (initialToolbar?.zoomMode !== 'fit-height') {
            await requireWorkspaceCommand(session.page, 'handleFitHeight');
        }
        await waitForWorkspaceToolbarSnapshot(session.page, {zoomMode: 'fit-height'});
        if ((await getWorkspaceToolbarSnapshot(session.page))?.continuousScroll !== false) {
            await requireWorkspaceCommand(session.page, 'handleToggleContinuousScroll');
        }
        await waitForWorkspaceToolbarSnapshot(session.page, {continuousScroll: false});
        await waitForToolbarCurrentPage(session, 1);
        expect(await waitForVisiblePageCanvas(session, 1, 20_000)).toBe(true);

        const viewportPoint = await session.page.evaluate(() => {
            const viewport = document.querySelector<HTMLElement>(
                '.editor-pane.is-active .workspace-host[data-workspace-active="true"] #pdf-viewer',
            );
            if (!viewport) {
                return null;
            }
            const rect = viewport.getBoundingClientRect();
            return {
                x: Math.round(rect.left + rect.width / 2),
                y: Math.round(rect.top + rect.height / 2),
            };
        });
        expect(viewportPoint).not.toBeNull();
        if (!viewportPoint) {
            return;
        }
        await session.page.mouse.move(viewportPoint.x, viewportPoint.y);

        try {
            // 1. Single small smooth/inertial mouse scroll (decaying tail > 180 ms) must flip +1, not +2.
            const smoothForward = await startTrustedWheelFling(session.page, {
                x: viewportPoint.x,
                y: viewportPoint.y,
                initialDeltaY: 36,
                finalDeltaY: 2,
                durationMs: 360,
                intervalMs: 16,
            });
            await smoothForward.finished;
            await delay(400);
            await waitForViewportQuiet(session.page, 500, 10_000);
            const afterSmoothForward = await readRenderedPage();
            expect(afterSmoothForward, JSON.stringify(afterSmoothForward)).toMatchObject({
                toolbarPage: 2,
                visiblePages: [2],
            });
            expect(await waitForVisiblePageCanvas(session, 2, 15_000)).toBe(true);

            // 2. Single vertical wheel gesture with mid-gesture horizontal/diagonal jitter must flip +1, not +2.
            await session.page.mouse.wheel({deltaY: 80});
            await delay(20);
            await session.page.mouse.wheel({
                deltaX: 12,
                deltaY: 2,
            });
            await delay(20);
            await session.page.mouse.wheel({deltaY: 20});
            await delay(400);
            await waitForViewportQuiet(session.page, 500, 10_000);
            const afterDiagonalJitter = await readRenderedPage();
            expect(afterDiagonalJitter, JSON.stringify(afterDiagonalJitter)).toMatchObject({
                toolbarPage: 3,
                visiblePages: [3],
            });
            expect(await waitForVisiblePageCanvas(session, 3, 15_000)).toBe(true);

            // 3. Separate reverse small smooth mouse scroll after idle must flip -1 cleanly, not -2.
            const smoothBackward = await startTrustedWheelFling(session.page, {
                x: viewportPoint.x,
                y: viewportPoint.y,
                initialDeltaY: -36,
                finalDeltaY: -2,
                durationMs: 360,
                intervalMs: 16,
            });
            await smoothBackward.finished;
            await delay(400);
            await waitForViewportQuiet(session.page, 500, 10_000);
            const afterSmoothBackward = await readRenderedPage();
            expect(afterSmoothBackward, JSON.stringify(afterSmoothBackward)).toMatchObject({
                toolbarPage: 2,
                visiblePages: [2],
            });
            expect(await waitForVisiblePageCanvas(session, 2, 15_000)).toBe(true);
        } finally {
            // Restore page 1 for the following test in this suite even on failure.
            await jumpToPageAndWaitForCanvas(session, 1);
        }
    }, 90_000);

    it('returns from page 6 to page 1 and closes cleanly using mouse wheel navigation', async () => {
        const session = sessionFixture.getSession();
        if (!pdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }
        const states: unknown[] = [];
        const collectState = () =>
            session.page.evaluate(() => {
                const viewport = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active .workspace-host[data-workspace-active="true"] #pdf-viewer',
                );
                const chassis = viewport?.closest<HTMLElement>('.document-viewer-chassis') ?? null;
                const currentPage = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.currentPage ?? null;
                const page =
                    currentPage === null
                        ? null
                        : (viewport?.querySelector<HTMLElement>(`.page_container[data-page="${String(currentPage)}"]`) ?? null);
                const canvas = page?.querySelector<HTMLCanvasElement>('.page_canvas canvas') ?? null;
                return {
                    canvasReady: Boolean(
                        page?.classList.contains('page_container--rendered') &&
                        canvas &&
                        canvas.width > 0 &&
                        canvas.height > 0 &&
                        !page.querySelector('.document-page-skeleton'),
                    ),
                    currentPage,
                    lifecycle: chassis?.dataset.viewportLifecycle ?? null,
                    requestedPage: Number(chassis?.dataset.viewportRequestedPage) || null,
                    skeletonVisible: Boolean(page?.querySelector('.document-page-skeleton')),
                    visualPage: Number(chassis?.dataset.viewportVisualPage) || null,
                    visualPresentation: chassis?.dataset.viewportVisualPresentation ?? null,
                };
            });

        const initialToolbar = await getWorkspaceToolbarSnapshot(session.page);
        if (initialToolbar?.zoomMode !== 'fit-height') {
            await requireWorkspaceCommand(session.page, 'handleFitHeight');
        }
        await session.page.waitForFunction(
            () => (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.zoomMode === 'fit-height',
            {timeout: 15_000},
        );
        const fitHeightToolbar = await getWorkspaceToolbarSnapshot(session.page);
        if (fitHeightToolbar?.continuousScroll !== false) {
            await requireWorkspaceCommand(session.page, 'handleToggleContinuousScroll');
        }
        await session.page.waitForFunction(
            () => (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.continuousScroll === false,
            {timeout: 15_000},
        );
        await waitForToolbarCurrentPage(session, 1);
        expect(await waitForVisiblePageCanvas(session, 1, 20_000)).toBe(true);

        const viewportPoint = await session.page.evaluate(() => {
            const viewport = document.querySelector<HTMLElement>(
                '.editor-pane.is-active .workspace-host[data-workspace-active="true"] #pdf-viewer',
            );
            if (!viewport) {
                return null;
            }
            const rect = viewport.getBoundingClientRect();
            return {
                x: Math.round(rect.left + rect.width / 2),
                y: Math.round(rect.top + rect.height / 2),
            };
        });
        expect(viewportPoint).not.toBeNull();
        if (!viewportPoint) {
            return;
        }

        await session.page.mouse.move(viewportPoint.x, viewportPoint.y);
        for (let targetPage = 2; targetPage <= 6; targetPage += 1) {
            await session.page.mouse.wheel({deltaY: 180});
            await waitForToolbarCurrentPage(session, targetPage);
            await delay(450);
            states.push(await collectState());
        }
        expect(await waitForVisiblePageCanvas(session, 6, 20_000)).toBe(true);

        for (let targetPage = 5; targetPage >= 1; targetPage -= 1) {
            await session.page.mouse.wheel({deltaY: -180});
            await waitForToolbarCurrentPage(session, targetPage);
            await delay(450);
            states.push(await collectState());
        }
        const firstPageCanvasReady = await waitForVisiblePageCanvas(session, 1, 20_000);
        const settledState = await collectState();
        states.push(settledState);
        expect(firstPageCanvasReady, JSON.stringify(settledState)).toBe(true);
        expect(settledState).toMatchObject({
            canvasReady: true,
            currentPage: 1,
            lifecycle: 'ready',
            requestedPage: 1,
            skeletonVisible: false,
            visualPage: 1,
            visualPresentation: 'canvas',
        });

        const trace = await collectTrace(session);
        await clickVisibleButtonByAriaLabel(session, '.tab.is-active .tab-close', 'Close Tab');
        await delay(1_000);
        const closeState = await session.page.evaluate(() => ({
            bodyText: document.body.innerText,
            title: document.title,
        }));
        writeTraceArtifact(
            {
                closeState,
                pdfPath,
                scenario: 'paged-fit-height-backward-wheel-and-close',
                settledState,
                states,
                trace,
            },
            PAGED_FIT_HEIGHT_BACKWARD_WHEEL_TRACE_OUTPUT_PATH,
        );
        expect(closeState.title).not.toContain('500');
        expect(closeState.bodyText).not.toContain('Invalid document viewport session');
        expect(closeState.bodyText).not.toContain('Internal Server Error');
    }, 90_000);
});

describe('Electron E2E - PDF Page Jump Rendering', () => {
    let pageJumpPdfPath: string | null = null;
    let pageJumpReady = false;

    const sessionFixture = createElectronE2ESessionFixture({
        restartBeforeEach: false,
        sessionName: () => `e2e-pdf-page-jump-${Date.now()}`,
        timeoutMs: 180_000,
    });

    beforeAll(async () => {
        const session = sessionFixture.getSession();

        pageJumpPdfPath = await resolvePageJumpPdfPath();
        await enableBufferedPdfTrace(session);
        await openPdfInApp(session.page, pageJumpPdfPath, 45_000);
        pageJumpReady = true;
    }, 90_000);

    beforeEach(async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady) {
            throw new Error('Page-jump suite setup did not complete');
        }
        const toolbar = await getWorkspaceToolbarSnapshot(session.page);
        if (toolbar?.continuousScroll === false) {
            await requireWorkspaceCommand(session.page, 'handleToggleContinuousScroll');
            await session.page.waitForFunction(
                () => (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.continuousScroll === true,
                {timeout: 15_000},
            );
        }
    }, 20_000);

    it('recovers facing fit-height rendering after accelerated wheel input at the scrollbar boundary', async () => {
        const session = sessionFixture.getSession();
        const originalViewport = session.page.viewport();
        const originalToolbar = await getWorkspaceToolbarSnapshot(session.page);
        try {
            // Setup a cover followed by spreads. At this width the cover fits;
            // a spread crosses the classic horizontal-scrollbar boundary.
            await session.page.setViewport({
                width: 1600,
                height: 1000,
            });
            await requireWorkspaceCommand(session.page, 'handleViewModeFacingFirstSingle');
            await requireWorkspaceCommand(session.page, 'setCustomZoomFromDisplay', [1]);
            await requireWorkspaceCommand(session.page, 'handleFitHeight');
            await jumpToPageAndWaitForCanvas(session, 1);
            const dimensions = await session.page.evaluate(() => {
                const viewer = document.querySelector<HTMLElement>('#pdf-viewer');
                const cover = viewer?.querySelector<HTMLElement>('.page_container[data-page="1"]');
                if (!viewer || !cover) {
                    throw new Error('Missing cover or viewport');
                }
                const rect = cover.getBoundingClientRect();
                const track = viewer.querySelector<HTMLElement>('[data-pdf-page-track]');
                if (!track) {
                    throw new Error('Missing page track');
                }
                const gap = Number.parseFloat(getComputedStyle(track).columnGap);
                const scrollbar = viewer.offsetWidth - viewer.clientWidth;
                // The old policy hides the bar once the shrunken spread fits,
                // then enlarges it again. Choose the middle of that interval.
                return {
                    width: Math.round(innerWidth - viewer.clientWidth + rect.width * 2 + gap - (rect.width / rect.height) * scrollbar),
                    scrollbar,
                };
            });
            expect(dimensions.scrollbar).toBeGreaterThan(0);
            await session.page.setViewport({
                width: dimensions.width,
                height: 1000,
            });
            await waitForVisiblePageCanvas(session, 1);
            const point = await session.page.$eval('#pdf-viewer', (viewer) => {
                const rect = viewer.getBoundingClientRect();
                return {
                    x: rect.x + rect.width * 0.6,
                    y: rect.y + rect.height * 0.5,
                };
            });
            const client = await session.page.createCDPSession();
            try {
                const pending: Array<Promise<unknown>> = [];
                for (let packet = 0; packet < 60; packet += 1) {
                    pending.push(
                        client.send('Input.dispatchMouseEvent', {
                            type: 'mouseWheel',
                            ...point,
                            deltaX: 0,
                            deltaY: 4000 * Math.exp(-packet / 25),
                            pointerType: 'mouse',
                        }),
                    );
                    await delay(8);
                }
                await Promise.all(pending);
            } finally {
                await client.detach();
            }
            await delay(1000);
            // L2: painted visible pages must recover within the settled deadline.
            // A transient canvas between two resize invalidations is not recovery.
            await session.page.waitForFunction(
                () => {
                    const viewer = document.querySelector<HTMLElement>('#pdf-viewer');
                    if (!viewer) {
                        return false;
                    }
                    const bounds = viewer.getBoundingClientRect();
                    const visible = Array.from(viewer.querySelectorAll<HTMLElement>('.page_container')).filter((page) => {
                        const rect = page.getBoundingClientRect();
                        return rect.bottom > bounds.top && rect.top < bounds.bottom;
                    });
                    return (
                        visible.length > 0 &&
                        visible.every(
                            (page) =>
                                page.dataset.pageVisual === 'ready' &&
                                page.dataset.pageRaster === 'current' &&
                                page.querySelector('canvas'),
                        )
                    );
                },
                {timeout: 10_000},
            );
            const observation = await session.page.evaluate(() => {
                const viewer = document.querySelector<HTMLElement>('#pdf-viewer');
                if (!viewer) {
                    throw new Error('Missing viewer');
                }
                return {
                    scrollTop: viewer.scrollTop,
                    clientHeight: viewer.clientHeight,
                };
            });
            expect(observation.scrollTop).toBeGreaterThan(1000);
            await delay(600);
            expect(await session.page.$eval('#pdf-viewer', (viewer) => viewer.clientHeight)).toBe(observation.clientHeight);
        } finally {
            await session.page.setViewport(originalViewport);
            const restoreViewMode =
                originalToolbar?.viewMode === 'facing'
                    ? 'handleViewModeFacing'
                    : originalToolbar?.viewMode === 'facing-first-single'
                      ? 'handleViewModeFacingFirstSingle'
                      : 'handleViewModeSingle';
            await requireWorkspaceCommand(session.page, restoreViewMode);
        }
    }, 60_000);

    it('keeps the toolbar on the final page after Last Page navigation settles', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady) {
            throw new Error('Page-jump suite setup did not complete');
        }

        await jumpToPageAndWaitForCanvas(session, 1);
        await waitForToolbarCurrentPage(session, 1);
        await session.page
            .waitForFunction(
                () =>
                    Array.from(document.querySelectorAll<HTMLElement>('.page-controls-current-primary')).some(
                        (element) => element.textContent?.trim() === 'ii',
                    ),
                {timeout: 15_000},
            )
            .catch(() => undefined);
        await requireWorkspaceCommand(session.page, 'handleFitHeight');
        await session.page.waitForFunction(
            () => (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.zoomMode === 'fit-height',
            {timeout: 15_000},
        );
        const finalPage = (await getWorkspaceToolbarSnapshot(session.page))?.totalPages ?? 0;
        expect(finalPage).toBeGreaterThan(1);
        await clickPageNavigationButton(session, 'Last Page');
        expect(await waitForVisiblePageCanvas(session, finalPage, 15_000)).toBe(true);

        // Let delayed scroll/viewport projections drain. The regression
        // rendered the final canvas correctly, then rewound only the toolbar
        // projection to page 1 after the navigation had visually settled.
        await delay(2_000);

        const toolbarSnapshot = await getWorkspaceToolbarSnapshot(session.page);
        writeTraceArtifact(
            {
                navigationControls: await collectNavigationControlState(session),
                rapidNavigationDebug: await collectRapidNavigationDebug(session),
                scenario: 'toolbar-last-page',
                toolbarSnapshot,
                trace: await collectTrace(session),
            },
            LAST_PAGE_TRACE_OUTPUT_PATH,
        );
        expect(toolbarSnapshot?.currentPage).toBe(finalPage);
    }, 60_000);

    it('keeps paged fit-height wheel navigation visually committed during sustained scrolling', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        await jumpToPageAndWaitForCanvas(session, 1);
        await waitForToolbarCurrentPage(session, 1);
        await requireWorkspaceCommand(session.page, 'handleFitHeight');
        await session.page.waitForFunction(
            () => (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.zoomMode === 'fit-height',
            {timeout: 15_000},
        );
        const beforePaged = await getWorkspaceToolbarSnapshot(session.page);
        if (beforePaged?.continuousScroll !== false) {
            await requireWorkspaceCommand(session.page, 'handleToggleContinuousScroll');
        }
        await session.page.waitForFunction(
            () => (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.continuousScroll === false,
            {timeout: 15_000},
        );
        expect(await waitForVisiblePageCanvas(session, 1, 15_000)).toBe(true);

        const viewportPoint = await session.page.evaluate(() => {
            const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
            if (!viewport) {
                return null;
            }
            const rect = viewport.getBoundingClientRect();
            return {
                x: Math.round(rect.left + rect.width / 2),
                y: Math.round(rect.top + rect.height / 2),
            };
        });
        expect(viewportPoint).not.toBeNull();
        if (!viewportPoint) {
            return;
        }

        const collectPagedState = () =>
            session.page.evaluate(() => {
                const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
                const chassis = viewport?.closest<HTMLElement>('.document-viewer-chassis') ?? null;
                const toolbar = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.() ?? null;
                const visible =
                    Array.from(viewport?.querySelectorAll<HTMLElement>('.page_container:not(.page_container--buffered)') ?? []).find(
                        (page) => {
                            const rect = page.getBoundingClientRect();
                            const viewportRect = viewport?.getBoundingClientRect();
                            return Boolean(viewportRect && rect.bottom > viewportRect.top && rect.top < viewportRect.bottom);
                        },
                    ) ?? null;
                const canvas = visible?.querySelector<HTMLCanvasElement>('.page_canvas canvas') ?? null;
                return {
                    canvasReady: Boolean(
                        visible?.classList.contains('page_container--rendered') &&
                        canvas &&
                        canvas.width > 0 &&
                        canvas.height > 0 &&
                        !visible.querySelector('.document-page-skeleton'),
                    ),
                    committedPage: Number(chassis?.dataset.viewportCommittedPage) || null,
                    currentPage: toolbar?.currentPage ?? 0,
                    lifecycle: chassis?.dataset.viewportLifecycle ?? null,
                    requestedPage: Number(chassis?.dataset.viewportRequestedPage) || null,
                    stagedRenderPage: Number(chassis?.dataset.viewportStagedRenderPage) || null,
                    stagedViewportPage: Number(chassis?.dataset.viewportStagedViewportPage) || null,
                    scrollTop: viewport?.scrollTop ?? -1,
                    visiblePage: Number(visible?.dataset.page) || null,
                    visualPage: Number(chassis?.dataset.viewportVisualPage) || null,
                    visualPresentation: chassis?.dataset.viewportVisualPresentation ?? null,
                };
            });
        const expectPagedStateConverged = (sample: Awaited<ReturnType<typeof collectPagedState>>) => {
            expect(sample.canvasReady, JSON.stringify(sample)).toBe(true);
            expect(sample.visiblePage, JSON.stringify(sample)).toBe(sample.currentPage);
            expect(sample.requestedPage, JSON.stringify(sample)).toBe(sample.currentPage);
            expect(sample.committedPage, JSON.stringify(sample)).toBe(sample.currentPage);
            expect(sample.lifecycle, JSON.stringify(sample)).toBe('ready');
            expect(sample.visualPage, JSON.stringify(sample)).toBe(sample.currentPage);
            expect(sample.visualPresentation, JSON.stringify(sample)).toBe('canvas');
            expect(sample.stagedRenderPage, JSON.stringify(sample)).toBeNull();
            expect(sample.stagedViewportPage, JSON.stringify(sample)).toBeNull();
        };
        const expectPagedStateOwned = (sample: Awaited<ReturnType<typeof collectPagedState>>) => {
            const diagnostics = JSON.stringify(sample);
            const isTargetOwnedSkeleton =
                !sample.canvasReady &&
                sample.visiblePage === sample.currentPage &&
                sample.requestedPage === sample.currentPage &&
                sample.committedPage !== sample.currentPage &&
                sample.lifecycle === 'transitioning' &&
                sample.visualPage === sample.currentPage &&
                sample.visualPresentation === 'skeleton' &&
                sample.stagedRenderPage === null &&
                sample.stagedViewportPage === null;
            if (isTargetOwnedSkeleton) {
                return;
            }
            expectPagedStateConverged(sample);
            expect(sample.canvasReady, diagnostics).toBe(true);
        };
        const collectConvergedPagedState = async () => {
            const deadline = Date.now() + 20_000;
            let sample = await collectPagedState();
            while (
                Date.now() < deadline &&
                !(
                    sample.canvasReady &&
                    sample.visiblePage === sample.currentPage &&
                    sample.requestedPage === sample.currentPage &&
                    sample.committedPage === sample.currentPage &&
                    sample.lifecycle === 'ready' &&
                    sample.visualPage === sample.currentPage &&
                    sample.visualPresentation === 'canvas' &&
                    sample.stagedRenderPage === null &&
                    sample.stagedViewportPage === null
                )
            ) {
                await delay(50);
                sample = await collectPagedState();
            }
            return sample;
        };
        const samples: Array<Awaited<ReturnType<typeof collectPagedState>>> = [];
        await session.page.mouse.move(viewportPoint.x, viewportPoint.y);
        for (let packet = 0; packet < 12; packet += 1) {
            await session.page.mouse.wheel({deltaY: 180});
            await delay(220);
            samples.push(await collectConvergedPagedState());
        }

        await delay(1_000);
        const forwardToolbar = await getWorkspaceToolbarSnapshot(session.page);
        const forwardPage = forwardToolbar?.currentPage ?? 0;
        const forwardCanvasReady = forwardPage > 1 && (await waitForVisiblePageCanvas(session, forwardPage, 20_000));
        const forwardFinalState = await collectPagedState();

        const reverseSamples: Array<Awaited<ReturnType<typeof collectPagedState>>> = [];
        for (let packet = 0; packet < 4; packet += 1) {
            await session.page.mouse.wheel({deltaY: -180});
            await delay(220);
            reverseSamples.push(await collectConvergedPagedState());
        }
        const reverseToolbar = await getWorkspaceToolbarSnapshot(session.page);
        const reversePage = reverseToolbar?.currentPage ?? 0;
        const reverseCanvasReady = reversePage > 0 && (await waitForVisiblePageCanvas(session, reversePage, 20_000));
        const reverseFinalState = await collectPagedState();

        await clickPageNavigationButton(session, 'First Page');
        await waitForToolbarCurrentPage(session, 1);
        const firstRecoveryCanvasReady = await waitForVisiblePageCanvas(session, 1, 20_000);
        const firstRecoveryState = await collectPagedState();

        // The toolbar click left the pointer on the toolbar; a person scrolls
        // with it back over the document.
        await session.page.mouse.move(viewportPoint.x, viewportPoint.y);
        const fastBurstStart = Date.now();
        let fastPostHoldPackets = 0;
        for (let packet = 0; packet < 24; packet += 1) {
            if (Date.now() - fastBurstStart >= 250) {
                fastPostHoldPackets += 1;
            }
            await session.page.mouse.wheel({deltaY: 180});
            await delay(40);
        }
        await delay(1_000);
        const fastToolbar = await getWorkspaceToolbarSnapshot(session.page);
        const fastPage = fastToolbar?.currentPage ?? 0;
        const fastCanvasReady = fastPage > 1 && (await waitForVisiblePageCanvas(session, fastPage, 20_000));
        const fastState = await collectPagedState();

        await clickPageNavigationButton(session, 'First Page');
        await waitForToolbarCurrentPage(session, 1);
        const postFastFirstCanvasReady = await waitForVisiblePageCanvas(session, 1, 20_000);
        const postFastFirstState = await collectPagedState();

        expect(postFastFirstCanvasReady).toBe(true);
        expectPagedStateConverged(postFastFirstState);
        const removedCurrentCanvas = await session.page.evaluate(() => {
            const canvas = document.querySelector<HTMLCanvasElement>('#pdf-viewer .page_container[data-page="1"] .page_canvas canvas');
            canvas?.remove();
            return Boolean(canvas);
        });
        expect(removedCurrentCanvas).toBe(true);
        await requireWorkspaceCommand(session.page, 'handleGoToPage', [1]);
        const samePageRecoveryCanvasReady = await waitForVisiblePageCanvas(session, 1, 20_000);
        const samePageRecoveryState = await collectPagedState();
        const trace = await collectTrace(session);
        writeTraceArtifact(
            {
                fastCanvasReady,
                fastState,
                fastToolbar,
                firstRecoveryCanvasReady,
                firstRecoveryState,
                forwardCanvasReady,
                forwardFinalState,
                forwardToolbar,
                pageJumpPdfPath,
                postFastFirstCanvasReady,
                postFastFirstState,
                samePageRecoveryCanvasReady,
                samePageRecoveryState,
                reverseCanvasReady,
                reverseFinalState,
                reverseSamples,
                reverseToolbar,
                samples,
                scenario: 'paged-fit-height-wheel-and-first-page-recovery',
                trace,
            },
            PAGED_FIT_HEIGHT_WHEEL_TRACE_OUTPUT_PATH,
        );

        expect(forwardPage).toBeGreaterThanOrEqual(12);
        expect(forwardCanvasReady).toBe(true);
        for (const [index, sample] of samples.entries()) {
            const previousPage = index === 0 ? 1 : samples[index - 1]!.currentPage;
            expectPagedStateOwned(sample);
            expect(sample.currentPage, JSON.stringify(sample)).toBeGreaterThanOrEqual(previousPage);
            expect(sample.currentPage, JSON.stringify(sample)).toBeLessThanOrEqual(previousPage + 1);
        }
        expect(samples.at(-1)?.visiblePage).toBe(forwardPage);
        expectPagedStateConverged(forwardFinalState);
        expect(reversePage).toBeLessThanOrEqual(forwardPage - 4);
        expect(reverseCanvasReady).toBe(true);
        for (const [index, sample] of reverseSamples.entries()) {
            const previousPage = index === 0 ? forwardPage : reverseSamples[index - 1]!.currentPage;
            expectPagedStateOwned(sample);
            expect(sample.currentPage, JSON.stringify(sample)).toBeLessThanOrEqual(previousPage);
            expect(sample.currentPage, JSON.stringify(sample)).toBeGreaterThanOrEqual(previousPage - 1);
        }
        expect(reverseSamples.at(-1)?.visiblePage).toBe(reversePage);
        expectPagedStateConverged(reverseFinalState);
        expect(firstRecoveryCanvasReady).toBe(true);
        expectPagedStateConverged(firstRecoveryState);
        expect(fastPage - 1).toBeGreaterThanOrEqual(Math.max(10, Math.ceil(0.6 * fastPostHoldPackets)));
        expect(fastCanvasReady).toBe(true);
        expectPagedStateConverged(fastState);
        expect(samePageRecoveryCanvasReady).toBe(true);
        expectPagedStateConverged(samePageRecoveryState);
    }, 90_000);

    it('flips once per rapid follow-up flick during a decaying tail while keeping a single flick bounded to one page', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        await jumpToPageAndWaitForCanvas(session, 1);
        await waitForToolbarCurrentPage(session, 1);
        await requireWorkspaceCommand(session.page, 'handleFitHeight');
        await session.page.waitForFunction(
            () => (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.zoomMode === 'fit-height',
            {timeout: 15_000},
        );
        const beforePaged = await getWorkspaceToolbarSnapshot(session.page);
        if (beforePaged?.continuousScroll !== false) {
            await requireWorkspaceCommand(session.page, 'handleToggleContinuousScroll');
        }
        await session.page.waitForFunction(
            () => (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.continuousScroll === false,
            {timeout: 15_000},
        );
        expect(await waitForVisiblePageCanvas(session, 1, 15_000)).toBe(true);

        const viewportPoint = await session.page.evaluate(() => {
            const rect = document.querySelector<HTMLElement>('#pdf-viewer')?.getBoundingClientRect();
            return rect ? {x: Math.round(rect.left + rect.width / 2), y: Math.round(rect.top + rect.height / 2)} : null;
        });
        expect(viewportPoint).not.toBeNull();
        if (!viewportPoint) {
            return;
        }
        await session.page.mouse.move(viewportPoint.x, viewportPoint.y);

        const dispatchWheelBurst = async (packets: ReadonlyArray<{delayAfterMs: number; deltaY: number}>) => {
            const client = await session.page.createCDPSession();
            try {
                for (const packet of packets) {
                    await client.send('Input.dispatchMouseEvent', {
                        type: 'mouseWheel',
                        x: viewportPoint.x,
                        y: viewportPoint.y,
                        deltaX: 0,
                        deltaY: packet.deltaY,
                        pointerType: 'mouse',
                    });
                    if (packet.delayAfterMs > 0) {
                        await delay(packet.delayAfterMs);
                    }
                }
            } finally {
                await client.detach().catch(() => undefined);
            }
        };

        // Single flick with a long decaying tail -> exactly 1 flip.
        const singleFling = await startTrustedWheelFling(session.page, {
            x: viewportPoint.x,
            y: viewportPoint.y,
            initialDeltaY: 120,
            finalDeltaY: 2,
            durationMs: 700,
            intervalMs: 16,
        });
        await singleFling.finished;
        await waitForViewportQuiet(session.page, 250);
        expect((await getWorkspaceToolbarSnapshot(session.page))?.currentPage).toBe(2);

        // Coalesced 1, 2, then 4-sample tail batches (at 1x, 2x, 4x spacing) stay bounded to 1 flip.
        await jumpToPageAndWaitForCanvas(session, 1);
        await waitForToolbarCurrentPage(session, 1);
        await waitForViewportQuiet(session.page, 250);
        await dispatchWheelBurst([
            {deltaY: 140, delayAfterMs: 32},
            {deltaY: 100, delayAfterMs: 32},
            {deltaY: 70, delayAfterMs: 32},
            {deltaY: 48, delayAfterMs: 32},
            {deltaY: 34, delayAfterMs: 32},
            {deltaY: 24, delayAfterMs: 32},
            {deltaY: 19, delayAfterMs: 32},
            {deltaY: 17, delayAfterMs: 32},
            {deltaY: 16, delayAfterMs: 32},
            {deltaY: 16, delayAfterMs: 32},
            {deltaY: 16, delayAfterMs: 64},
            {deltaY: 30, delayAfterMs: 128},
            {deltaY: 54, delayAfterMs: 32},
            {deltaY: 12, delayAfterMs: 0},
        ]);
        await waitForViewportQuiet(session.page, 250);
        expect((await getWorkspaceToolbarSnapshot(session.page))?.currentPage).toBe(2);

        // Four rapid flagged flicks (active contact separated by native momentum tails) -> page 2, 3, 4, 5.
        await jumpToPageAndWaitForCanvas(session, 1);
        await waitForToolbarCurrentPage(session, 1);
        await waitForViewportQuiet(session.page, 250);
        const dispatchFlaggedFlick = (peak: number) =>
            session.page.evaluate(async (peakDelta: number) => {
                const viewer = document.querySelector<HTMLElement>('#pdf-viewer');
                if (!viewer) {
                    throw new Error('Missing #pdf-viewer');
                }
                const nextFrame = () => new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
                const send = (deltaY: number, momentum: boolean) => {
                    viewer.dispatchEvent(
                        new WheelEvent('wheel', {
                            bubbles: true,
                            cancelable: true,
                            deltaMode: 0,
                            deltaX: 0,
                            deltaY,
                            momentum,
                        } as WheelEventInit),
                    );
                };
                for (const ratio of [0.55, 0.85, 1]) {
                    send(Math.round(peakDelta * ratio), false);
                    await nextFrame();
                }
                for (let step = 0; step < 8; step += 1) {
                    send(Math.max(4, Math.round(peakDelta * 0.7 * Math.exp(-step / 4))), true);
                    await nextFrame();
                }
            }, peak);
        for (const [expectedPage, peak] of [
            [2, 140],
            [3, 60],
            [4, 48],
            [5, 30],
        ] as const) {
            await dispatchFlaggedFlick(peak);
            await waitForToolbarCurrentPage(session, expectedPage);
        }
        await waitForViewportQuiet(session.page, 250);
        expect((await getWorkspaceToolbarSnapshot(session.page))?.currentPage).toBe(5);
        expect(await waitForVisiblePageCanvas(session, 5, 20_000)).toBe(true);
    });

    it('renders page 7 after toolbar next navigation to page 10 and previous navigation back', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        let targetCanvasMounted = false;
        let visiblePages: IVisiblePageState[] = [];
        let navigationControls: Awaited<ReturnType<typeof collectNavigationControlState>> | null = null;
        let trace: IPdfRenderTraceEntry[] = [];

        try {
            await jumpToPageAndWaitForCanvas(session, 1);
            await waitForToolbarCurrentPage(session, 1);

            for (let pageNumber = 2; pageNumber <= 10; pageNumber += 1) {
                await clickPageNavigationButton(session, 'Next Page');
                await waitForToolbarCurrentPage(session, pageNumber);
                await delay(150);
            }

            for (let pageNumber = 9; pageNumber >= 7; pageNumber -= 1) {
                await clickPageNavigationButton(session, 'Previous Page');
                await waitForToolbarCurrentPage(session, pageNumber);
                await delay(150);
            }

            targetCanvasMounted = await waitForVisiblePageCanvas(session, 7, 12_000);
            visiblePages = await collectVisiblePageState(session);
            navigationControls = await collectNavigationControlState(session);
            trace = await collectTrace(session);
        } finally {
            if (visiblePages.length === 0) {
                visiblePages = await collectVisiblePageState(session).catch(() => []);
            }
            navigationControls ??= await collectNavigationControlState(session).catch(() => null);
            if (trace.length === 0) {
                trace = await collectTrace(session).catch(() => []);
            }
            const blankVisiblePages = visiblePages.filter((page) => !page.hasCanvas || !page.renderedClass);
            const targetPageState = visiblePages.find((page) => page.page === 7) ?? null;
            writeTraceArtifact(
                {
                    pdfPath: pageJumpPdfPath,
                    scenario: 'toolbar-next-to-10-prev-to-7',
                    navigationControls,
                    visiblePages,
                    targetPageState,
                    targetCanvasMounted,
                    blankVisiblePages,
                    trace,
                },
                NEXT_PREV_TRACE_OUTPUT_PATH,
            );
        }

        const blankVisiblePages = visiblePages.filter((page) => !page.hasCanvas || !page.renderedClass);
        const targetPageState = visiblePages.find((page) => page.page === 7) ?? null;

        expect(targetCanvasMounted).toBe(true);
        expect(targetPageState).not.toBeNull();
        expect(targetPageState?.topmost).toBe(true);
        expect(blankVisiblePages).toEqual([]);
    }, 70_000);

    it('advances the chassis current page when PageDown is pressed in the viewer', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page navigation fixture is unavailable');
        }

        await jumpToPageAndWaitForCanvas(session, 1);
        await waitForToolbarCurrentPage(session, 1);
        // Keyboard paging is inert inside editable controls, so make sure an
        // earlier scenario has not left focus in the page-label input.
        await session.page.evaluate(() => {
            const active = document.activeElement;
            if (active instanceof HTMLElement) {
                active.blur();
            }
        });

        await session.page.keyboard.press('PageDown');
        await waitForToolbarCurrentPage(session, 2);

        const chassisCurrentPage = await session.page.evaluate(() => {
            const host =
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]') ??
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const chassis = host?.querySelector<HTMLElement>('.document-viewer-chassis') ?? null;
            return chassis?.dataset.chassisCurrentPage ?? null;
        });

        expect(chassisCurrentPage).toBe('2');
    }, 70_000);

    // Owner report 2026-10-10: in paged mode at about 350%, Zoom In and
    // Command-wheel threw the reader onto the previous page. The hidden
    // neighbours stay mounted at a fixed offset that a page wider than two
    // viewports overlaps, and the zoom anchor was read from one of them.
    it('keeps the page and the point under the pointer when zooming a paged page wider than the window', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady) {
            throw new Error('Page-jump suite setup did not complete');
        }
        const layoutBefore = await getWorkspaceToolbarSnapshot(session.page);
        const client = await session.page.createCDPSession();
        const readPointUnder = (fraction: {x: number; y: number}) =>
            session.page.evaluate((point: {x: number; y: number}) => {
                const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
                if (!viewport) {
                    return null;
                }
                const viewportRect = viewport.getBoundingClientRect();
                const x = viewportRect.left + viewport.clientWidth * point.x;
                const y = viewportRect.top + viewport.clientHeight * point.y;
                const contains = (element: HTMLElement) => {
                    const rect = element.getBoundingClientRect();
                    return x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom;
                };
                const shown = viewport.querySelector<HTMLElement>('.page_container[data-page]:not(.page_container--buffered)');
                const shownRect = shown?.getBoundingClientRect();
                return {
                    clientX: x,
                    clientY: y,
                    hiddenPageUnderPoint: Array.from(viewport.querySelectorAll<HTMLElement>('.page_container--buffered')).some(contains),
                    page: Number(shown?.dataset.page) || null,
                    pageXFraction: shownRect ? (x - shownRect.left) / shownRect.width : null,
                    pageYFraction: shownRect ? (y - shownRect.top) / shownRect.height : null,
                    pageWiderThanTwoWindows: (shownRect?.width ?? 0) > window.innerWidth * 2,
                    toolbarPage: (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.currentPage ?? null,
                };
            }, fraction);
        const expectSamePoint = (before: Awaited<ReturnType<typeof readPointUnder>>, after: Awaited<ReturnType<typeof readPointUnder>>) => {
            const diagnostics = JSON.stringify({
                after,
                before,
            });
            expect(after?.page, diagnostics).toBe(5);
            expect(after?.toolbarPage, diagnostics).toBe(5);
            expect(Math.abs((after?.pageXFraction ?? 0) - (before?.pageXFraction ?? 1)), diagnostics).toBeLessThan(0.01);
            expect(Math.abs((after?.pageYFraction ?? 0) - (before?.pageYFraction ?? 1)), diagnostics).toBeLessThan(0.01);
        };

        try {
            await jumpToPageAndWaitForCanvas(session, 5);
            await waitForToolbarCurrentPage(session, 5);
            await requireWorkspaceCommand(session.page, 'handleToggleContinuousScroll');
            await waitForWorkspaceToolbarSnapshot(session.page, {continuousScroll: false});
            await requireWorkspaceCommand(session.page, 'setCustomZoomFromDisplay', [4]);
            await waitForWorkspaceToolbarSnapshot(session.page, {
                currentPage: 5,
                effectiveZoom: 4,
            });
            expect(await waitForVisiblePageCanvas(session, 5, 15_000)).toBe(true);
            // The reader pans to the left part of the page, where the hidden
            // neighbours sit under the viewport centre.
            const centre = await readPointUnder({
                x: 0.5,
                y: 0.5,
            });
            await client.send('Input.dispatchMouseEvent', {
                type: 'mouseWheel',
                x: centre?.clientX ?? 0,
                y: centre?.clientY ?? 0,
                deltaX: -100_000,
                deltaY: 0,
                pointerType: 'mouse',
            });
            await waitForAnimationFrames(session.page, 3);

            const beforeButton = await readPointUnder({
                x: 0.5,
                y: 0.5,
            });
            expect(beforeButton, JSON.stringify(beforeButton)).toMatchObject({
                page: 5,
                pageWiderThanTwoWindows: true,
            });
            expect(beforeButton?.pageXFraction ?? 1, JSON.stringify(beforeButton)).toBeLessThan(0.5);
            await clickVisibleToolbarButton(session.page, 'Zoom In');
            await waitForWorkspaceToolbarSnapshot(session.page, {minEffectiveZoom: 4.05});
            await waitForAnimationFrames(session.page, 3);
            expectSamePoint(
                beforeButton,
                await readPointUnder({
                    x: 0.5,
                    y: 0.5,
                }),
            );

            const pointer = {
                x: 0.3,
                y: 0.3,
            };
            const beforeWheel = await readPointUnder(pointer);
            expect(beforeWheel?.pageXFraction ?? 1, JSON.stringify(beforeWheel)).toBeLessThan(0.5);
            const zoomBeforeWheel = (await getWorkspaceToolbarSnapshot(session.page))?.effectiveZoom ?? 0;
            for (let packet = 0; packet < 3; packet += 1) {
                await client.send('Input.dispatchMouseEvent', {
                    type: 'mouseWheel',
                    x: beforeWheel?.clientX ?? 0,
                    y: beforeWheel?.clientY ?? 0,
                    deltaX: 0,
                    deltaY: -40,
                    // Command-wheel on macOS, Control-wheel elsewhere.
                    modifiers: process.platform === 'darwin' ? 4 : 2,
                    pointerType: 'mouse',
                });
                await delay(16);
            }
            await waitForWorkspaceToolbarSnapshot(session.page, {minEffectiveZoom: zoomBeforeWheel + 0.05});
            await waitForAnimationFrames(session.page, 3);
            expectSamePoint(beforeWheel, await readPointUnder(pointer));
        } finally {
            await client.detach().catch(() => undefined);
            await restoreViewerLayout(session, layoutBefore);
        }
    }, 70_000);

    it('renders the final page after twenty rapid next-page clicks', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        let targetCanvasMounted = false;
        let visiblePages: IVisiblePageState[] = [];
        let navigationControls: Awaited<ReturnType<typeof collectNavigationControlState>> | null = null;
        let rapidNavigationDebug: Awaited<ReturnType<typeof collectRapidNavigationDebug>> | null = null;
        let trace: IPdfRenderTraceEntry[] = [];
        let frameSamples: Awaited<ReturnType<typeof collectRapidNavigationFrameSamples>> = [];
        let toolbarReachedTarget = false;
        let failureMessage: string | null = null;

        try {
            await jumpToPageAndWaitForCanvas(session, 1);
            await waitForToolbarCurrentPage(session, 1);

            for (let step = 0; step < 20; step += 1) {
                await clickPageNavigationButton(session, 'Next Page');
            }
            await waitForToolbarCurrentPage(session, 21);
            toolbarReachedTarget = true;

            targetCanvasMounted = await waitForVisiblePageCanvas(session, 21, 14_000);
            frameSamples = await collectRapidNavigationFrameSamples(session);
            await waitForAnimationFrames(session.page, 2);
            await waitForVisibleMountedPdfCanvases(session.page, 5_000);
            visiblePages = await collectVisiblePageState(session);
            navigationControls = await collectNavigationControlState(session);
            rapidNavigationDebug = await collectRapidNavigationDebug(session);
            trace = await collectTrace(session);
        } catch (error) {
            failureMessage = getErrorMessage(error);
            throw error;
        } finally {
            if (visiblePages.length === 0) {
                visiblePages = await collectVisiblePageState(session).catch(() => []);
            }
            navigationControls ??= await collectNavigationControlState(session).catch(() => null);
            rapidNavigationDebug ??= await collectRapidNavigationDebug(session).catch(() => null);
            if (trace.length === 0) {
                trace = await collectTrace(session).catch(() => []);
            }
            const blankVisiblePages = visiblePages.filter((page) => !page.hasCanvas || !page.renderedClass);
            const targetPageState = visiblePages.find((page) => page.page === 21) ?? null;
            writeTraceArtifact(
                {
                    pdfPath: pageJumpPdfPath,
                    scenario: 'toolbar-rapid-next-to-21',
                    failureMessage,
                    frameSamples,
                    navigationControls,
                    rapidNavigationDebug,
                    toolbarReachedTarget,
                    visiblePages,
                    targetPageState,
                    targetCanvasMounted,
                    blankVisiblePages,
                    trace,
                },
                RAPID_NEXT_TRACE_OUTPUT_PATH,
            );
        }

        const blankVisiblePages = visiblePages.filter((page) => !page.hasCanvas || !page.renderedClass);
        const targetPageState = visiblePages.find((page) => page.page === 21) ?? null;

        expect(targetCanvasMounted).toBe(true);
        expect(targetPageState).not.toBeNull();
        expect(targetPageState?.topmost).toBe(true);
        expect(blankVisiblePages).toEqual([]);
    }, 80_000);

    it('keeps the first committed page crisp without a quality-promotion replacement after revisit', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        await jumpToPageAndWaitForCanvas(session, 1);
        await waitForScannedFixturePageIdentity(session.page, 1, 15_000);
        const marker = `first-commit-${String(Date.now())}`;
        const initial = await collectCommittedCanvasQuality(session, 1, marker);
        expect(initial).not.toBeNull();
        expect(initial?.rendered).toBe(true);
        expect(initial?.skeletonVisible).toBe(false);
        // CSS layout can land between physical pixels. Requiring the ratio to
        // be exactly >= 1 rejects a canvas that covers every whole CSS pixel
        // (for example 5044 / 5044.999). Keep the crispness tripwire at the
        // actual raster boundary instead of comparing a rounded ratio.
        expect(initial?.backingWidth).toBeGreaterThanOrEqual(Math.floor(initial?.cssWidth ?? 0));
        expect(initial?.backingHeight).toBeGreaterThanOrEqual(Math.floor(initial?.cssHeight ?? 0));
        expect(initial?.luminanceVariance).toBeGreaterThan(0);

        await clickPageNavigationButton(session, 'Next Page');
        await waitForToolbarCurrentPage(session, 2);
        expect(await waitForVisiblePageCanvas(session, 2, 15_000)).toBe(true);
        await clickPageNavigationButton(session, 'Previous Page');
        await waitForToolbarCurrentPage(session, 1);
        expect(await waitForVisiblePageCanvas(session, 1, 15_000)).toBe(true);

        const revisited = await collectCommittedCanvasQuality(session, 1);
        expect(revisited).not.toBeNull();
        expect(revisited).toMatchObject({
            backingHeight: initial?.backingHeight,
            backingWidth: initial?.backingWidth,
            marker,
            rendered: true,
            skeletonVisible: false,
        });
        expect(revisited?.cssHeight).toBeCloseTo(initial?.cssHeight ?? 0, 1);
        expect(revisited?.cssWidth).toBeCloseTo(initial?.cssWidth ?? 0, 1);
        expect(revisited?.backingScaleX).toBeCloseTo(initial?.backingScaleX ?? 0, 3);
        expect(revisited?.backingScaleY).toBeCloseTo(initial?.backingScaleY ?? 0, 3);
        expect(revisited?.luminanceVariance).toBeCloseTo(initial?.luminanceVariance ?? 0, 3);
    }, 60_000);

    it('keeps exact page-track geometry and renders every visible page beyond the initial wheel buffer', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        await jumpToPageAndWaitForCanvas(session, 1);
        await waitForVisibleMountedPdfCanvases(session.page, 15_000);
        await waitForScannedFixturePageIdentity(session.page, 1, 15_000);

        const samples = [await collectPdfVirtualizationSnapshot(session.page)];
        const initialPageGaps = await collectConsecutivePageGaps(session);
        let maxMountedPage = Math.max(...samples[0]!.mountedPages.map((page) => page.pageNumber));
        const wheelScrollViolations: string[] = [];
        for (let step = 0; step < 60 && maxMountedPage < 30; step += 1) {
            const previous = samples.at(-1)!;
            const deltaY = Math.max(300, Math.round(previous.viewportHeight * 0.8));
            const settlement = await wheelPdfViewportAndWaitForSettlement(session.page, deltaY);
            const sample = await collectPdfVirtualizationSnapshot(session.page);
            const expectedScrollTop = Math.min(settlement.initialScrollTop + deltaY, settlement.maxScrollTop);
            if (Math.abs(settlement.finalScrollTop - expectedScrollTop) > 1) {
                wheelScrollViolations.push(
                    `step ${step}: scrollTop ${settlement.finalScrollTop}px, expected ${expectedScrollTop}px after ${deltaY}px wheel`,
                );
            }
            samples.push(sample);
            maxMountedPage = Math.max(maxMountedPage, ...sample.mountedPages.map((page) => page.pageNumber));
        }

        await waitForVisibleMountedPdfCanvases(session.page, 15_000);
        await waitForAnimationFrames(session.page, 2);
        samples.push(await collectPdfVirtualizationSnapshot(session.page));

        const finalSample = samples.at(-1)!;
        const finalPageGaps = await collectConsecutivePageGaps(session);
        const geometryViolations = findPdfVirtualizationContractViolations(samples);
        const uncommittedVisiblePages = finalSample.visiblePages.filter(
            (page) => !page.canvasConnected || page.canvasWidth <= 0 || page.canvasHeight <= 0 || !page.rendered || page.skeletonVisible,
        );
        writeTraceArtifact(
            {
                geometryViolations,
                maxMountedPage,
                initialPageGaps,
                finalPageGaps,
                samples,
                scenario: 'continuous-wheel-beyond-initial-buffer',
                uncommittedVisiblePages,
                wheelScrollViolations,
            },
            CONTINUOUS_SCROLL_TRACE_OUTPUT_PATH,
        );

        expect(maxMountedPage).toBeGreaterThanOrEqual(30);
        expect(finalSample.totalPages).toBe(GENERATED_PAGE_JUMP_PAGE_COUNT);
        await waitForScannedFixturePageIdentity(session.page, finalSample.visiblePages[0]?.pageNumber ?? maxMountedPage, 15_000);
        expect(uncommittedVisiblePages).toEqual([]);
        expect(geometryViolations).toEqual([]);
        expect(wheelScrollViolations).toEqual([]);
        expect(initialPageGaps.length).toBeGreaterThan(0);
        expect(finalPageGaps.length).toBeGreaterThan(0);
        for (const pageGap of [...initialPageGaps, ...finalPageGaps]) {
            expect(pageGap.gap, JSON.stringify(pageGap)).toBeCloseTo(20, 0);
        }
    }, 90_000);

    it('keeps trusted fast scroll, toolbar semantics, and subsequent navigation synchronized', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        await jumpToPageAndWaitForCanvas(session, 1);
        await waitForToolbarCurrentPage(session, 1);
        await requireWorkspaceCommand(session.page, 'setCustomZoomFromDisplay', [5.33]);
        await session.page.waitForFunction(
            () => (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.zoomMode === 'custom',
            {timeout: 15_000},
        );
        expect(await waitForVisiblePageCanvas(session, 1, 15_000)).toBe(true);

        const viewport = await session.page.evaluate(() => {
            const element = document.querySelector<HTMLElement>('#pdf-viewer');
            if (!element) {
                return null;
            }
            const rect = element.getBoundingClientRect();
            const testWindow = window as Window & {
                __trustedFastScrollRaf?: number;
                __trustedFastScrollSamples?: Array<Record<string, unknown>>;
                __trustedFastScrollCount?: number;
            };
            testWindow.__trustedFastScrollSamples = [];
            testWindow.__trustedFastScrollCount = 0;
            element.addEventListener(
                'scroll',
                (event) => {
                    if (event.isTrusted) {
                        testWindow.__trustedFastScrollCount = (testWindow.__trustedFastScrollCount ?? 0) + 1;
                    }
                },
                {passive: true},
            );
            const sample = () => {
                const viewerRect = element.getBoundingClientRect();
                const visiblePages = Array.from(element.querySelectorAll<HTMLElement>('.page_container[data-page]')).filter((page) => {
                    const pageRect = page.getBoundingClientRect();
                    return pageRect.bottom > viewerRect.top && pageRect.top < viewerRect.bottom;
                });
                const occupied = visiblePages.some((page) => {
                    const canvas = page.querySelector<HTMLCanvasElement>('.page_canvas canvas');
                    const skeleton = page.querySelector<HTMLElement>('.document-page-skeleton');
                    const skeletonRect = skeleton?.getBoundingClientRect() ?? null;
                    const skeletonStyle = skeleton ? getComputedStyle(skeleton) : null;
                    return Boolean(
                        (canvas && canvas.width > 0 && canvas.height > 0) ||
                        (skeleton &&
                            skeletonStyle?.display !== 'none' &&
                            skeletonStyle?.visibility !== 'hidden' &&
                            (skeletonRect?.width ?? 0) > 0 &&
                            (skeletonRect?.height ?? 0) > 0),
                    );
                });
                const chassis = element.closest<HTMLElement>('.document-viewer-chassis');
                testWindow.__trustedFastScrollSamples?.push({
                    occupied,
                    observedPage: Number(chassis?.dataset.viewportObservedPage ?? 0),
                    requestedPage: Number(chassis?.dataset.viewportRequestedPage ?? 0),
                    scrollTop: Math.round(element.scrollTop),
                    toolbarPage:
                        (testWindow as Window & IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.currentPage ??
                        null,
                    visiblePages: visiblePages.map((page) => Number(page.dataset.page)),
                });
                testWindow.__trustedFastScrollRaf = requestAnimationFrame(sample);
            };
            testWindow.__trustedFastScrollRaf = requestAnimationFrame(sample);
            return {
                maxScrollTop: Math.max(0, element.scrollHeight - element.clientHeight),
                x: Math.round(rect.left + rect.width / 2),
                y: Math.round(rect.top + rect.height / 2),
            };
        });
        expect(viewport).not.toBeNull();
        if (!viewport) {
            return;
        }

        await session.page.mouse.move(viewport.x, viewport.y);
        // The preceding geometry scenario can leave this shared viewer
        // scrolled while it returns to page-one toolbar semantics. Discard
        // those pre-input frames: this assertion covers the trusted wheel
        // sequence below, not the prior scenario's teardown window.
        await session.page.evaluate(() => {
            const testWindow = window as Window & {
                __trustedFastScrollSamples?: Array<Record<string, unknown>>;
                __trustedFastScrollCount?: number;
            };
            testWindow.__trustedFastScrollSamples = [];
            testWindow.__trustedFastScrollCount = 0;
        });
        // Chromium can coalesce one enormous synthetic wheel delta under
        // hosted-runner load. Drive several ordinary trusted wheel events so
        // the scroll observer sees the same sequence a user produces.
        for (let attempt = 0; attempt < 12; attempt += 1) {
            await session.page.mouse.wheel({deltaY: Math.max(1_600, Math.round(viewport.maxScrollTop * 0.08))});
            await delay(120);
            const synchronized = await session.page.evaluate(() => {
                const toolbarPage = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.currentPage ?? 0;
                const chassis = document.querySelector<HTMLElement>('.document-viewer-chassis');
                return toolbarPage > 20 && Number(chassis?.dataset.viewportObservedPage ?? 0) === toolbarPage;
            });
            if (synchronized) {
                break;
            }
        }
        await session.page.waitForFunction(
            () => {
                const toolbarPage = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.currentPage ?? 0;
                const chassis = document.querySelector<HTMLElement>('.document-viewer-chassis');
                const observedPage = Number(chassis?.dataset.viewportObservedPage ?? 0);
                return toolbarPage > 20 && observedPage === toolbarPage;
            },
            {timeout: 20_000},
        );
        await waitForVisibleMountedPdfCanvases(session.page, 20_000);
        await waitForAnimationFrames(session.page, 8);

        const beforeNext = (await getWorkspaceToolbarSnapshot(session.page))?.currentPage ?? 0;
        expect(beforeNext).toBeGreaterThan(20);
        const totalPages = (await getWorkspaceToolbarSnapshot(session.page))?.totalPages ?? 0;
        expect(beforeNext).toBeLessThan(totalPages);

        const result = await session.page.evaluate(() => {
            const testWindow = window as Window & {
                __trustedFastScrollRaf?: number;
                __trustedFastScrollSamples?: Array<{
                    occupied: boolean;
                    observedPage: number;
                    requestedPage: number;
                    scrollTop: number;
                    toolbarPage: number | null;
                    visiblePages: number[];
                }>;
                __trustedFastScrollCount?: number;
            };
            if (testWindow.__trustedFastScrollRaf !== undefined) {
                cancelAnimationFrame(testWindow.__trustedFastScrollRaf);
            }
            return {
                samples: testWindow.__trustedFastScrollSamples ?? [],
                trustedScrollCount: testWindow.__trustedFastScrollCount ?? 0,
            };
        });
        const movingSamples = result.samples.filter((sample) => sample.scrollTop > 0);
        const blankSamples = movingSamples.filter((sample) => !sample.occupied || sample.visiblePages.length === 0);
        const synchronizedSamples = movingSamples.filter((sample) => sample.observedPage > 0 && sample.toolbarPage === sample.observedPage);
        writeTraceArtifact(
            {
                beforeNext,
                blankSamples,
                result,
                scenario: 'trusted-fast-scroll-at-533-percent',
                synchronizedSamples,
            },
            TRUSTED_FAST_SCROLL_TRACE_OUTPUT_PATH,
        );

        expect(result.trustedScrollCount).toBeGreaterThan(0);
        expect(movingSamples.length).toBeGreaterThan(0);
        expect(blankSamples).toEqual([]);
        expect(synchronizedSamples.length).toBeGreaterThan(0);
        expect(synchronizedSamples.every((sample) => sample.requestedPage === 1)).toBe(true);

        // The sampler covers the trusted-scroll contract. Stop it before the
        // separate toolbar-navigation transition, whose commit may briefly
        // retain the old physical scroll offset.
        await clickPageNavigationButton(session, 'Next Page');
        await waitForToolbarCurrentPage(session, beforeNext + 1);
        expect(await waitForVisiblePageCanvas(session, beforeNext + 1, 20_000)).toBe(true);
    }, 90_000);

    it('returns to the first page after trusted fast scroll leaves the requested page stale', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        await jumpToPageAndWaitForCanvas(session, 1);
        await waitForToolbarCurrentPage(session, 1);
        await requireWorkspaceCommand(session.page, 'setCustomZoomFromDisplay', [1.44]);
        await session.page.waitForFunction(
            () => (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.zoomMode === 'custom',
            {timeout: 15_000},
        );

        const viewport = await session.page.evaluate(() => {
            const element = document.querySelector<HTMLElement>('#pdf-viewer');
            if (!element) {
                return null;
            }
            const rect = element.getBoundingClientRect();
            return {
                maxScrollTop: Math.max(0, element.scrollHeight - element.clientHeight),
                x: Math.round(rect.left + rect.width / 2),
                y: Math.round(rect.top + rect.height / 2),
            };
        });
        expect(viewport).not.toBeNull();
        if (!viewport) {
            return;
        }

        await session.page.mouse.move(viewport.x, viewport.y);
        for (let attempt = 0; attempt < 48; attempt += 1) {
            const scrollState = await session.page.evaluate(() => {
                const element = document.querySelector<HTMLElement>('#pdf-viewer');
                const chassis = document.querySelector<HTMLElement>('.document-viewer-chassis');
                const toolbar = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.();
                return {
                    currentPage: toolbar?.currentPage ?? 0,
                    maxScrollTop: element ? Math.max(0, element.scrollHeight - element.clientHeight) : 0,
                    observedPage: Number(chassis?.dataset.viewportObservedPage ?? 0),
                    scrollTop: element?.scrollTop ?? 0,
                    totalPages: toolbar?.totalPages ?? 0,
                };
            });
            if (
                scrollState.totalPages > 1 &&
                scrollState.currentPage === scrollState.totalPages &&
                scrollState.observedPage === scrollState.totalPages &&
                scrollState.scrollTop >= scrollState.maxScrollTop - 1
            ) {
                break;
            }
            await session.page.mouse.wheel({deltaY: Math.max(1_600, Math.round(scrollState.maxScrollTop || viewport.maxScrollTop))});
            await delay(120);
        }
        await session.page.waitForFunction(
            () => {
                const toolbar = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.();
                const chassis = document.querySelector<HTMLElement>('.document-viewer-chassis');
                return Boolean(
                    toolbar &&
                    toolbar.totalPages > 1 &&
                    toolbar.currentPage === toolbar.totalPages &&
                    Number(chassis?.dataset.viewportObservedPage ?? 0) === toolbar.totalPages,
                );
            },
            {timeout: 20_000},
        );
        await waitForVisibleMountedPdfCanvases(session.page, 20_000);

        const collectState = () =>
            session.page.evaluate(() => {
                const element = document.querySelector<HTMLElement>('#pdf-viewer');
                const chassis = document.querySelector<HTMLElement>('.document-viewer-chassis');
                const toolbar = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.();
                const viewportRect = element?.getBoundingClientRect() ?? null;
                const visiblePages =
                    element && viewportRect
                        ? Array.from(element.querySelectorAll<HTMLElement>('.page_container[data-page]'))
                              .filter((page) => {
                                  const rect = page.getBoundingClientRect();
                                  return rect.bottom > viewportRect.top && rect.top < viewportRect.bottom;
                              })
                              .map((page) => Number(page.dataset.page))
                        : [];
                return {
                    chassis: {...chassis?.dataset},
                    clientHeight: element?.clientHeight ?? -1,
                    scrollHeight: element?.scrollHeight ?? -1,
                    scrollTop: element?.scrollTop ?? -1,
                    toolbarPage: toolbar?.currentPage ?? 0,
                    totalPages: toolbar?.totalPages ?? 0,
                    visiblePages,
                };
            });

        const beforeFirst = await collectState();
        await session.page.evaluate(() => {
            const traceWindow = window as IE2EWindow & {__clearPdfRenderTrace?: () => void};
            traceWindow.__clearPdfRenderTrace?.();
        });
        await clickPageNavigationButton(session, 'First Page');
        await delay(2_000);
        const afterFirst = await collectState();
        const trace = await collectTrace(session);
        writeTraceArtifact(
            {
                afterFirst,
                beforeFirst,
                scenario: 'trusted-fast-scroll-last-to-first-page',
                trace,
            },
            TRUSTED_FAST_SCROLL_FIRST_PAGE_TRACE_OUTPUT_PATH,
        );

        expect(Number(beforeFirst.chassis.viewportRequestedPage), JSON.stringify(beforeFirst)).toBe(1);
        expect(Number(beforeFirst.chassis.viewportObservedPage), JSON.stringify(beforeFirst)).toBe(beforeFirst.totalPages);
        expect(afterFirst.toolbarPage, JSON.stringify(afterFirst)).toBe(1);
        expect(afterFirst.visiblePages, JSON.stringify(afterFirst)).toContain(1);
        expect(afterFirst.scrollTop, JSON.stringify(afterFirst)).toBeLessThan(afterFirst.clientHeight);
        expect(await waitForVisiblePageCanvas(session, 1, 20_000)).toBe(true);
    }, 90_000);

    it('keeps First Page authoritative after a Control-wheel tail at owner geometry', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        const originalViewport = session.page.viewport();
        const originalToolbar = await getWorkspaceToolbarSnapshot(session.page);
        if (!originalToolbar) {
            throw new Error('Toolbar snapshot is unavailable before the Control-wheel layout change');
        }
        let client: Awaited<ReturnType<typeof session.page.createCDPSession>> | null = null;
        try {
            await session.page.setViewport({
                width: 1200,
                height: 1000,
            });
            await requireWorkspaceCommand(session.page, 'handleViewModeFacingFirstSingle');
            await requireWorkspaceCommand(session.page, 'handleFitHeight');
            if (!originalToolbar.showSidebar) {
                await requireWorkspaceCommand(session.page, 'handleToggleSidebar');
            }
            await jumpToPageAndWaitForCanvas(session, 1);
            await waitForToolbarCurrentPage(session, 1);

            const point = await session.page.evaluate(() => {
                const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
                const rect = viewport?.getBoundingClientRect();
                return rect
                    ? {
                          x: Math.round(rect.left + rect.width / 2),
                          y: Math.round(rect.top + rect.height / 2),
                      }
                    : null;
            });
            expect(point).not.toBeNull();
            if (!point) {
                return;
            }
            await session.page.mouse.move(point.x, point.y);

            client = await session.page.createCDPSession();
            await client.send('Emulation.setCPUThrottlingRate', {rate: 6});
            // macOS routes Control-wheel to native scrolling; other platforms
            // zoom on Control-wheel and scroll with an unmodified wheel.
            const platformScrollModifiers = process.platform === 'darwin' ? 2 : 0;
            const dispatchControlWheel = async (count: number) => {
                const packets: Array<Promise<unknown>> = [];
                for (let index = 0; index < count; index += 1) {
                    packets.push(
                        client!.send('Input.dispatchMouseEvent', {
                            type: 'mouseWheel',
                            x: point.x,
                            y: point.y,
                            deltaX: 0,
                            deltaY: Math.round(100_000 * Math.exp(-index / 40)),
                            modifiers: platformScrollModifiers,
                            pointerType: 'mouse',
                        }),
                    );
                }
                return Promise.allSettled(packets);
            };
            const dispatchTrustedClick = async (clickPoint: {x: number; y: number}) => {
                for (const type of ['mouseMoved', 'mousePressed', 'mouseReleased'] as const) {
                    await client!.send('Input.dispatchMouseEvent', {
                        type,
                        x: clickPoint.x,
                        y: clickPoint.y,
                        button: type === 'mouseMoved' ? 'none' : 'left',
                        clickCount: type === 'mouseMoved' ? 0 : 1,
                        pointerType: 'mouse',
                    });
                }
            };

            await dispatchControlWheel(12);
            await session.page.waitForFunction(
                () => {
                    const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
                    const toolbarPage =
                        (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.currentPage ?? 0;
                    return Boolean(viewport && toolbarPage > 20 && viewport.scrollTop > viewport.clientHeight * 4);
                },
                {timeout: 15_000},
            );
            const before = await session.page.evaluate(() => {
                const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
                const chassis = viewport?.closest<HTMLElement>('.document-viewer-chassis');
                const toolbar = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.();
                return {
                    chassis: {...chassis?.dataset},
                    scrollTop: viewport?.scrollTop ?? -1,
                    clientHeight: viewport?.clientHeight ?? -1,
                    toolbarPage: toolbar?.currentPage ?? 0,
                };
            });

            await session.page.evaluate(() => {
                const traceWindow = window as IE2EWindow & {__clearPdfRenderTrace?: () => void};
                traceWindow.__clearPdfRenderTrace?.();
            });
            const firstControl = await session.page.evaluate(() => {
                const button = Array.from(
                    document.querySelectorAll<HTMLButtonElement>('.page-controls button[aria-label="First Page"]'),
                ).find((candidate) => {
                    const rect = candidate.getBoundingClientRect();
                    const style = window.getComputedStyle(candidate);
                    return (
                        !candidate.disabled &&
                        candidate.getAttribute('aria-disabled') !== 'true' &&
                        rect.width > 8 &&
                        rect.height > 8 &&
                        style.display !== 'none' &&
                        style.visibility !== 'hidden'
                    );
                });
                if (!button) {
                    return null;
                }
                const rect = button.getBoundingClientRect();
                return {
                    ariaDisabled: button.getAttribute('aria-disabled'),
                    disabled: button.disabled,
                    label: button.getAttribute('aria-label'),
                    x: Math.round(rect.left + rect.width / 2),
                    y: Math.round(rect.top + rect.height / 2),
                };
            });
            expect(firstControl).toMatchObject({
                ariaDisabled: null,
                disabled: false,
                label: 'First Page',
            });
            if (!firstControl) {
                return;
            }

            // Keep the tail live while the deliberate First Page pointer is
            // delivered through the same trusted CDP input channel.
            const tail = dispatchControlWheel(72);
            await delay(8);
            await dispatchTrustedClick(firstControl);
            await tail;
            try {
                await session.page.waitForFunction(
                    () =>
                        (() => {
                            const toolbar = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.();
                            const chassis = document.querySelector<HTMLElement>('.document-viewer-chassis');
                            return toolbar?.currentPage === 1 && chassis?.dataset.viewportRequestedPage === '1';
                        })(),
                    {timeout: 5_000},
                );
            } catch (error) {
                const failure = await session.page.evaluate((clickPoint) => {
                    const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
                    const chassis = viewport?.closest<HTMLElement>('.document-viewer-chassis');
                    const toolbar = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.();
                    const button = Array.from(
                        document.querySelectorAll<HTMLButtonElement>('.page-controls button[aria-label="First Page"]'),
                    ).find((candidate) => {
                        const rect = candidate.getBoundingClientRect();
                        return rect.width > 8 && rect.height > 8;
                    });
                    const pointTarget = clickPoint ? document.elementFromPoint(clickPoint.x, clickPoint.y) : null;
                    return {
                        activeElement: document.activeElement?.outerHTML?.slice(0, 500) ?? null,
                        button: button
                            ? {
                                  ariaDisabled: button.getAttribute('aria-disabled'),
                                  disabled: button.disabled,
                                  label: button.getAttribute('aria-label'),
                                  rect: (() => {
                                      const rect = button.getBoundingClientRect();
                                      return {
                                          bottom: rect.bottom,
                                          height: rect.height,
                                          left: rect.left,
                                          right: rect.right,
                                          top: rect.top,
                                          width: rect.width,
                                      };
                                  })(),
                              }
                            : null,
                        chassis: {...chassis?.dataset},
                        clickPoint,
                        elementAtClickPoint: pointTarget?.outerHTML?.slice(0, 500) ?? null,
                        scrollTop: viewport?.scrollTop ?? -1,
                        toolbar: toolbar ?? null,
                        viewport: viewport
                            ? {
                                  clientHeight: viewport.clientHeight,
                                  scrollHeight: viewport.scrollHeight,
                              }
                            : null,
                    };
                }, firstControl);
                const failureTrace = await collectTrace(session);
                writeTraceArtifact(
                    {
                        before,
                        error: getErrorMessage(error),
                        failure,
                        scenario: 'ctrl-wheel-tail-first-page-owner-geometry-wait-failure',
                        trace: failureTrace,
                    },
                    CTRL_WHEEL_FIRST_PAGE_FAILURE_OUTPUT_PATH,
                );
                await session.page.screenshot({path: CTRL_WHEEL_FIRST_PAGE_FAILURE_SCREENSHOT_PATH});
                throw error;
            }
            await session.page.waitForFunction(
                () => {
                    const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
                    const chassis = viewport?.closest<HTMLElement>('.document-viewer-chassis');
                    const toolbar = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.();
                    const page = viewport?.querySelector<HTMLElement>('.page_container[data-page="1"]');
                    if (!viewport || !chassis || !toolbar || !page) {
                        return false;
                    }
                    return (
                        toolbar.currentPage === 1 &&
                        chassis.dataset.viewportRequestedPage === '1' &&
                        chassis.dataset.viewportLifecycle === 'ready' &&
                        chassis.dataset.viewportVisualPage === '1' &&
                        chassis.dataset.viewportVisualPresentation === 'canvas' &&
                        viewport.scrollTop < viewport.clientHeight &&
                        page.classList.contains('page_container--rendered') &&
                        page.querySelector<HTMLCanvasElement>('.page_canvas canvas') !== null
                    );
                },
                {timeout: 10_000},
            );
            const after = await session.page.evaluate(() => {
                const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
                const viewportRect = viewport?.getBoundingClientRect() ?? null;
                const chassis = viewport?.closest<HTMLElement>('.document-viewer-chassis');
                const toolbar = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.();
                const visiblePages =
                    viewport && viewportRect
                        ? Array.from(viewport.querySelectorAll<HTMLElement>('.page_container[data-page]'))
                              .filter((page) => {
                                  const rect = page.getBoundingClientRect();
                                  return rect.bottom > viewportRect.top && rect.top < viewportRect.bottom;
                              })
                              .map((page) => ({
                                  canvas: Boolean(page.querySelector<HTMLCanvasElement>('.page_canvas canvas')),
                                  page: Number(page.dataset.page) || null,
                                  rendered: page.classList.contains('page_container--rendered'),
                                  topmost:
                                      document
                                          .elementFromPoint(
                                              Math.max(viewportRect.left, page.getBoundingClientRect().left) +
                                                  (Math.min(viewportRect.right, page.getBoundingClientRect().right) -
                                                      Math.max(viewportRect.left, page.getBoundingClientRect().left)) /
                                                      2,
                                              Math.max(viewportRect.top, page.getBoundingClientRect().top) +
                                                  (Math.min(viewportRect.bottom, page.getBoundingClientRect().bottom) -
                                                      Math.max(viewportRect.top, page.getBoundingClientRect().top)) /
                                                      2,
                                          )
                                          ?.closest('.page_container') === page,
                              }))
                        : [];
                return {
                    chassis: {...chassis?.dataset},
                    clientHeight: viewport?.clientHeight ?? -1,
                    scrollTop: viewport?.scrollTop ?? -1,
                    toolbarPage: toolbar?.currentPage ?? 0,
                    visiblePages,
                };
            });
            const trace = await collectTrace(session);
            writeTraceArtifact(
                {
                    after,
                    before,
                    scenario: 'ctrl-wheel-tail-first-page-owner-geometry',
                    trace,
                },
                CTRL_WHEEL_FIRST_PAGE_TRACE_OUTPUT_PATH,
            );

            expect(
                after.toolbarPage,
                JSON.stringify({
                    before,
                    after,
                }),
            ).toBe(1);
            expect(
                after.chassis.openSurfaceDocumentId,
                JSON.stringify({
                    before,
                    after,
                }),
            ).toBe(before.chassis.openSurfaceDocumentId);
            expect(
                after.chassis.openSurfaceDocumentRevision,
                JSON.stringify({
                    before,
                    after,
                }),
            ).toBe(before.chassis.openSurfaceDocumentRevision);
            expect(
                after.chassis.openSurfaceGeneration,
                JSON.stringify({
                    before,
                    after,
                }),
            ).toBe(before.chassis.openSurfaceGeneration);
            expect(
                after.chassis.viewportRequestedPage,
                JSON.stringify({
                    before,
                    after,
                }),
            ).toBe('1');
            expect(
                after.scrollTop,
                JSON.stringify({
                    before,
                    after,
                }),
            ).toBeLessThan(after.clientHeight);
            expect(
                after.visiblePages,
                JSON.stringify({
                    before,
                    after,
                }),
            ).toEqual(
                expect.arrayContaining([
                    expect.objectContaining({
                        canvas: true,
                        page: 1,
                        rendered: true,
                        topmost: true,
                    }),
                ]),
            );
        } finally {
            if (client) {
                await client.send('Emulation.setCPUThrottlingRate', {rate: 1}).catch(() => undefined);
                await client.detach().catch(() => undefined);
            }
            if (originalViewport) {
                await session.page.setViewport(originalViewport);
            }
            await restoreViewerLayout(session, originalToolbar);
        }
    }, 90_000);

    it('recovers when trusted scroll supersedes an in-flight navigation', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        // Race the navigation alone. A fit change still re-anchoring the
        // viewport would move it after the wheel, and a facing spread would
        // step Next Page by two.
        await setFitWidthAndWaitForPage(session, 1);
        await waitForSettledViewport(session, 1);

        const totalPages = (await getWorkspaceToolbarSnapshot(session.page))?.totalPages ?? 0;
        const targetPage = Math.max(2, Math.floor(totalPages * 0.72));
        const viewport = await session.page.evaluate(() => {
            const element = document.querySelector<HTMLElement>('#pdf-viewer');
            if (!element) {
                return null;
            }
            const rect = element.getBoundingClientRect();
            return {
                x: Math.round(rect.left + rect.width / 2),
                y: Math.round(rect.top + rect.height / 2),
            };
        });
        expect(viewport).not.toBeNull();
        if (!viewport) {
            throw new Error('PDF viewport disappeared before the half-commit interruption');
        }
        await session.page.mouse.move(viewport.x, viewport.y);
        const stopThrottle = await throttleRendererMainThread(session, 50);
        let inFlight: Record<string, string | undefined> = {};
        let recovered: Record<string, string | undefined> = {};
        try {
            inFlight = await session.page.evaluate(async (target: number) => {
                const api = (window as IRapidNavigationProbeWindow).__evbTestApi;
                if (!api) {
                    return {commandAvailable: 'false'};
                }
                // The command itself is synchronous. Do not await the wrapper:
                // return control to CDP immediately after capturing the
                // transition so the trusted wheel packet can race the render.
                void api.callActiveWorkspaceCommand('handleGoToPage', [target]);
                // Allow Vue's synchronous state projection to flush to the
                // chassis attributes without yielding a compositor frame.
                await Promise.resolve();
                const chassis = document.querySelector<HTMLElement>('.document-viewer-chassis');
                return {
                    ...chassis?.dataset,
                    commandAvailable: 'true',
                };
            }, targetPage);
            // Make the trusted interruption cross the target page even when
            // the throttled navigation commits before Chromium dispatches the
            // wheel packet. A small downward delta can remain inside the
            // target page on hosted runners and therefore never supersede the
            // navigation this scenario is meant to exercise.
            await session.page.mouse.wheel({deltaY: -1_000_000});

            await session.page
                .waitForFunction(
                    () => {
                        const chassis = document.querySelector<HTMLElement>('.document-viewer-chassis');
                        const toolbarPage =
                            (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.currentPage ?? 0;
                        const observedPage = Number(chassis?.dataset.viewportObservedPage ?? 0);
                        return (
                            chassis?.dataset.viewportLifecycle === 'ready' &&
                            observedPage > 0 &&
                            toolbarPage === observedPage &&
                            !chassis.dataset.viewportStagedViewportPage &&
                            !chassis.dataset.viewportStagedRenderPage
                        );
                    },
                    {timeout: 10_000},
                )
                .catch(() => undefined);
            const evidence = await session.page.evaluate(() => {
                const chassis = document.querySelector<HTMLElement>('.document-viewer-chassis');
                const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
                const toolbar = (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.();
                return {
                    recovered: {
                        ...chassis?.dataset,
                        scrollTop: String(viewport?.scrollTop ?? -1),
                        toolbarPage: String(toolbar?.currentPage ?? 0),
                    },
                };
            });
            recovered = evidence.recovered;
        } finally {
            await stopThrottle();
        }

        expect(inFlight.commandAvailable).toBe('true');
        expect(Number(inFlight.viewportRequestedPage), JSON.stringify(inFlight)).toBe(targetPage);
        expect(Number(inFlight.viewportCommittedPage), JSON.stringify(inFlight)).toBe(1);
        expect(inFlight.viewportLifecycle, JSON.stringify(inFlight)).toBe('transitioning');
        expect(Number(recovered.viewportRequestedPage), JSON.stringify(recovered)).toBe(1);
        expect(Number(recovered.viewportCommittedPage), JSON.stringify(recovered)).toBe(1);
        const observedPage = Number(recovered.viewportObservedPage);
        expect(observedPage, JSON.stringify(recovered)).toBeGreaterThan(0);
        expect(Number(recovered.toolbarPage), JSON.stringify(recovered)).toBe(observedPage);
        expect(recovered.viewportLifecycle, JSON.stringify(recovered)).toBe('ready');
        expect(recovered.viewportStagedViewportPage, JSON.stringify(recovered)).toBe('');
        expect(recovered.viewportStagedRenderPage, JSON.stringify(recovered)).toBe('');
        expect(observedPage).toBeLessThan(totalPages);

        await clickPageNavigationButton(session, 'Next Page');
        await waitForToolbarCurrentPage(session, observedPage + 1);
        expect(await waitForVisiblePageCanvas(session, observedPage + 1, 20_000)).toBe(true);
        writeTraceArtifact(
            {
                inFlight,
                observedPage,
                recovered,
                scenario: 'trusted-scroll-supersedes-in-flight-navigation',
                targetPage,
            },
            IN_FLIGHT_SCROLL_TRACE_OUTPUT_PATH,
        );
    }, 120_000);

    it('never exposes a frame without a page skeleton or committed canvas during rapid Next then Fit Width', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        await jumpToPageAndWaitForCanvas(session, 1);
        await waitForVisibleMountedPdfCanvases(session.page, 15_000);
        await requireWorkspaceCommand(session.page, 'handleActualSize');
        await session.page.waitForFunction(
            () => (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.zoomMode === 'custom',
            {timeout: 15_000},
        );
        await waitForVisiblePageCanvas(session, 1, 15_000);
        expect((await getWorkspaceToolbarSnapshot(session.page))?.zoomMode).toBe('custom');
        await installCommittedSurfaceSampler(session.page);

        let surfaceTrace: Awaited<ReturnType<typeof stopCommittedSurfaceSampler>> = {frames: []};
        try {
            await clickPageNavigationButton(session, 'Next Page');
            await requireWorkspaceCommand(session.page, 'handleFitWidth');
            await waitForToolbarCurrentPage(session, 2);
            await session.page.waitForFunction(
                () => (window as IRapidNavigationProbeWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.zoomMode === 'fit-width',
                {timeout: 15_000},
            );
            expect(await waitForVisiblePageCanvas(session, 2, 15_000)).toBe(true);
            await waitForAnimationFrames(session.page, 10);
        } finally {
            surfaceTrace = await stopCommittedSurfaceSampler(session.page);
        }

        const missingVisualFrames = findMissingVisualFrames(surfaceTrace.frames);
        writeTraceArtifact(
            {
                missingVisualFrames,
                scenario: 'rapid-next-then-fit-width',
                surfaceTrace,
            },
            NEXT_FIT_WIDTH_TRACE_OUTPUT_PATH,
        );

        // A cached target can complete within two browser-presentable RAFs;
        // both frames are still inspected for an owned shell or committed
        // canvas, so fast completion must not be treated as missing evidence.
        expect(surfaceTrace.frames.length).toBeGreaterThanOrEqual(2);
        expect(missingVisualFrames).toEqual([]);
        expect((await getWorkspaceToolbarSnapshot(session.page))?.zoomMode).toBe('fit-width');
    }, 60_000);

    it('shows skeleton pages in phase with the page track behind a trusted wheel fling', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        const originalViewport = session.page.viewport();
        try {
            await session.page.setViewport({
                width: 1600,
                height: 1000,
            });
            await setFitWidthAndWaitForPage(session, 60);
            const point = await session.page.evaluate(() => {
                const rect = document.querySelector<HTMLElement>('#pdf-viewer')?.getBoundingClientRect();
                return rect
                    ? {
                          x: Math.round(rect.left + rect.width / 2),
                          y: Math.round(rect.top + rect.height / 2),
                      }
                    : null;
            });
            expect(point).not.toBeNull();
            if (!point) {
                return;
            }
            await session.page.mouse.move(point.x, point.y);

            // On macOS the compositor shows this backdrop wherever a fling
            // outruns raster. A hidden Linux session scrolls in step with the
            // main thread, so read what the backdrop would show from its layout.
            await session.page.evaluate(() => {
                const probe: IFlingBackdropProbe = {
                    frames: [],
                    stopped: false,
                };
                (window as IFlingBackdropProbeWindow).__evbFlingBackdropProbe = probe;
                const sample = () => {
                    if (probe.stopped) {
                        return;
                    }
                    const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
                    const strip = document.querySelector<HTMLElement>('.document-viewer-fling-backdrop__strip');
                    const viewportRect = viewport?.getBoundingClientRect();
                    if (viewport && viewportRect) {
                        const inView = (rect: DOMRect) => rect.bottom > viewportRect.top && rect.top < viewportRect.bottom;
                        const shellTops = Array.from(document.querySelectorAll<HTMLElement>('.document-viewer-fling-backdrop__page'))
                            .map((shell) => shell.getBoundingClientRect())
                            .map((rect) => rect.top);
                        const pageTops = Array.from(
                            viewport.querySelectorAll<HTMLElement>('.page_container:not(.page_container--buffered)'),
                        )
                            .map((page) => page.getBoundingClientRect())
                            .filter(inView)
                            .map((rect) => rect.top);
                        const misalignment =
                            pageTops.length === 0 || shellTops.length === 0
                                ? null
                                : Math.max(
                                      ...pageTops.map((pageTop) => Math.min(...shellTops.map((shellTop) => Math.abs(shellTop - pageTop)))),
                                  );
                        probe.frames.push({
                            misalignment,
                            scrollTop: viewport.scrollTop,
                            visible: strip !== null && Number(window.getComputedStyle(strip).opacity) > 0.99,
                        });
                    }
                    requestAnimationFrame(sample);
                };
                requestAnimationFrame(sample);
            });
            const fling = await startTrustedWheelFling(session.page, {
                x: point.x,
                y: point.y,
                initialDeltaY: 6_000,
                finalDeltaY: 1_500,
                durationMs: 1_200,
            });
            await fling.finished;
            const flingFrames = await session.page.evaluate(() => {
                const probe = (window as IFlingBackdropProbeWindow).__evbFlingBackdropProbe;
                if (!probe) {
                    return [];
                }
                probe.stopped = true;
                return probe.frames;
            });
            const visibleFrames = flingFrames.filter((frame) => frame.visible);
            // A scroll timeline is sampled once per frame, while a wheel packet
            // can move the main-thread offset later in the same frame. Only a
            // frame whose offset did not move since the last one compares the
            // strip with the pages at the same offset.
            const misalignments = flingFrames.flatMap((frame, index) =>
                frame.visible && frame.misalignment !== null && frame.scrollTop === flingFrames[index - 1]?.scrollTop
                    ? [frame.misalignment]
                    : [],
            );
            writeTraceArtifact(
                {
                    flingFrames,
                    scenario: 'fling-backdrop-phase',
                },
                FLING_BACKDROP_TRACE_OUTPUT_PATH,
            );
            expect(visibleFrames.length).toBeGreaterThanOrEqual(10);
            expect(misalignments.length).toBeGreaterThanOrEqual(10);
            expect(Math.max(...misalignments)).toBeLessThanOrEqual(2);

            // The strip hides once its hold after the fling has run out.
            await session.page.waitForFunction(
                () => {
                    const strip = document.querySelector<HTMLElement>('.document-viewer-fling-backdrop__strip');
                    return strip !== null && Number(window.getComputedStyle(strip).opacity) === 0;
                },
                {timeout: 5_000},
            );
            // Rest is judged by the pixels the user sees, once the pages are
            // painted and the fling no longer moves the viewport.
            await session.page.waitForFunction(
                () => {
                    const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
                    if (!viewport) {
                        return false;
                    }
                    const bounds = viewport.getBoundingClientRect();
                    const visible = Array.from(viewport.querySelectorAll<HTMLElement>('.page_container')).filter((page) => {
                        const rect = page.getBoundingClientRect();
                        return rect.bottom > bounds.top && rect.top < bounds.bottom;
                    });
                    return (
                        visible.length > 0 && visible.every((page) => page.dataset.pageVisual === 'ready' && page.querySelector('canvas'))
                    );
                },
                {timeout: 10_000},
            );
            // The fling has stopped moving the viewport.
            await session.page.waitForFunction(
                () =>
                    new Promise<boolean>((resolve) => {
                        const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
                        const start = viewport?.scrollTop ?? -1;
                        let frames = 0;
                        const check = () => {
                            if ((viewport?.scrollTop ?? -1) !== start) {
                                resolve(false);
                                return;
                            }
                            frames += 1;
                            if (frames >= 10) {
                                resolve(true);
                                return;
                            }
                            requestAnimationFrame(check);
                        };
                        requestAnimationFrame(check);
                    }),
                {timeout: 10_000},
            );

            const rest = await session.page.evaluate(() => {
                const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
                const page = viewport?.querySelector<HTMLElement>('.page_container:not(.page_container--buffered)');
                const backdrop = document.querySelector<HTMLElement>('.document-viewer-fling-backdrop');
                const swatch = document.createElement('canvas').getContext('2d');
                if (!viewport || !page || !backdrop || !swatch) {
                    return null;
                }
                swatch.fillStyle = window.getComputedStyle(document.documentElement).getPropertyValue('--app-document-viewer-bg');
                swatch.fillRect(0, 0, 1, 1);
                const viewportRect = viewport.getBoundingClientRect();
                const pageRect = page.getBoundingClientRect();
                return {
                    background: Array.from(swatch.getImageData(0, 0, 1, 1).data.slice(0, 3)),
                    marginX: (viewportRect.left + pageRect.left) / 2,
                    marginY: viewportRect.top + viewportRect.height / 2,
                    windowWidth: window.innerWidth,
                };
            });
            expect(rest).not.toBeNull();
            if (!rest) {
                return;
            }
            const screenshot = await session.page.screenshot({type: 'png'});
            const image = await loadImage(Buffer.from(screenshot));
            const ratio = image.width / rest.windowWidth;
            const canvas = createCanvas(image.width, image.height);
            const context = canvas.getContext('2d');
            context.drawImage(image, 0, 0);
            const marginPixel = Array.from(
                context.getImageData(Math.round(rest.marginX * ratio), Math.round(rest.marginY * ratio), 1, 1).data.slice(0, 3),
            );
            writeTraceArtifact(
                {
                    flingFrames,
                    marginPixel,
                    rest,
                    scenario: 'fling-backdrop-phase',
                },
                FLING_BACKDROP_TRACE_OUTPUT_PATH,
            );

            // At rest the viewer looks as before: its margin is the viewer background.
            marginPixel.forEach((channel, index) => {
                expect(Math.abs(channel - (rest.background[index] ?? 0))).toBeLessThanOrEqual(3);
            });

            // Nothing of the strip shows at rest: the viewport paints the same
            // pixels with the strip hidden.
            const viewportClip = await session.page.$eval('#pdf-viewer', (viewer) => {
                const rect = viewer.getBoundingClientRect();
                return {
                    x: rect.x,
                    y: rect.y,
                    width: rect.width,
                    height: rect.height,
                };
            });
            const restScrollTop = await session.page.$eval('#pdf-viewer', (viewer) => viewer.scrollTop);
            const withStrip = await session.page.screenshot({
                type: 'png',
                clip: viewportClip,
                // A capture beyond the viewport resizes the page for the shot,
                // and the viewer re-anchors its scroll on a resize.
                captureBeyondViewport: false,
            });
            const hideStrip = await session.page.addStyleTag({
                content: '.document-viewer-fling-backdrop__strip { visibility: hidden !important; }',
            });
            await waitForAnimationFrames(session.page, 5);
            const withoutStrip = await session.page.screenshot({
                type: 'png',
                clip: viewportClip,
                captureBeyondViewport: false,
            });
            await hideStrip.evaluate((style) => style.remove());
            expect(await session.page.$eval('#pdf-viewer', (viewer) => viewer.scrollTop)).toBe(restScrollTop);
            const [shown, hidden] = await Promise.all([loadImage(Buffer.from(withStrip)), loadImage(Buffer.from(withoutStrip))]);
            const pixelsOf = (source: typeof shown) => {
                const target = createCanvas(source.width, source.height).getContext('2d');
                target.drawImage(source, 0, 0);
                return target.getImageData(0, 0, source.width, source.height).data;
            };
            const shownPixels = pixelsOf(shown);
            const hiddenPixels = pixelsOf(hidden);
            let strayPixels = 0;
            for (let index = 0; index < shownPixels.length; index += 4) {
                if ([0, 1, 2].some((channel) => Math.abs((shownPixels[index + channel] ?? 0) - (hiddenPixels[index + channel] ?? 0)) > 3)) {
                    strayPixels += 1;
                }
            }
            expect(strayPixels).toBe(0);
        } finally {
            await session.page
                .evaluate(() => {
                    const probeWindow = window as IFlingBackdropProbeWindow;
                    if (probeWindow.__evbFlingBackdropProbe) {
                        probeWindow.__evbFlingBackdropProbe.stopped = true;
                    }
                    delete probeWindow.__evbFlingBackdropProbe;
                })
                .catch(() => undefined);
            if (originalViewport) {
                await session.page.setViewport(originalViewport);
            }
        }
    }, 60_000);

    it('keeps the page skeleton through rapid trusted Next clicks instead of flashing bare pages', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        const originalViewport = session.page.viewport();
        let stopThrottle: (() => Promise<void>) | null = null;
        try {
            await session.page.setViewport({
                width: 1600,
                height: 1000,
            });
            await setFitWidthAndWaitForPage(session, 200);
            const nextButton = await revealForPointer(session.page, '.page-controls button[aria-label^="Next Page"]');

            await session.page.evaluate(() => {
                const probe: IBarePageProbe = {
                    frames: [],
                    stopped: false,
                };
                (window as IBarePageProbeWindow).__evbBarePageProbe = probe;
                const startedAt = performance.now();
                const sample = () => {
                    if (probe.stopped) {
                        return;
                    }
                    const viewport = document.querySelector<HTMLElement>('#pdf-viewer');
                    const viewportRect = viewport?.getBoundingClientRect();
                    const centerY = viewportRect ? viewportRect.top + viewportRect.height / 2 : 0;
                    const page = viewport
                        ? Array.from(viewport.querySelectorAll<HTMLElement>('.page_container:not(.page_container--buffered)')).find(
                              (candidate) => {
                                  const rect = candidate.getBoundingClientRect();
                                  return rect.top <= centerY && rect.bottom >= centerY;
                              },
                          )
                        : undefined;
                    const skeleton = page?.querySelector<HTMLElement>('.document-page-skeleton');
                    const skeletonStyle = skeleton ? window.getComputedStyle(skeleton) : null;
                    // A skeleton still holding back its reveal is a bare page to the reader.
                    const showsSkeleton = Boolean(
                        skeletonStyle && skeletonStyle.display !== 'none' && Number.parseFloat(skeletonStyle.opacity) > 0.01,
                    );
                    // The page's committed pixels, which show before its text layer is ready.
                    const painted = page?.dataset.pageVisual === 'ready';
                    probe.frames.push({
                        bare: page !== undefined && !painted && !showsSkeleton,
                        elapsedMs: performance.now() - startedAt,
                        page: page ? Number(page.dataset.page) : null,
                    });
                    requestAnimationFrame(sample);
                };
                requestAnimationFrame(sample);
            });
            // Scanned pages render slower than a reader clicks; throttling
            // keeps each target still loading when the next click lands.
            stopThrottle = await throttleRendererMainThread(session, 4);
            // A reader's burst repeats the point aimed at once; re-aiming each
            // click would slow the burst the throttle is timing.
            for (let click = 0; click < 10; click += 1) {
                await session.page.mouse.click(nextButton.x, nextButton.y);
                await delay(90);
            }
            await stopThrottle();
            stopThrottle = null;
            await delay(600);
            const toolbarPage = (await getWorkspaceToolbarSnapshot(session.page))?.currentPage ?? null;
            const frames = await session.page.evaluate(() => {
                const probe = (window as IBarePageProbeWindow).__evbBarePageProbe;
                if (!probe) {
                    return [];
                }
                probe.stopped = true;
                return probe.frames;
            });
            const barePages = [...new Set(frames.filter((frame) => frame.bare).map((frame) => frame.page))];
            writeTraceArtifact(
                {
                    barePages,
                    frames,
                    nextButton,
                    scenario: 'rapid-trusted-next-skeleton-continuity',
                    toolbarPage,
                },
                RAPID_NEXT_SKELETON_TRACE_OUTPUT_PATH,
            );

            expect(toolbarPage).toBe(210);
            expect(frames.length).toBeGreaterThan(20);
            // The first command may hold the skeleton back briefly so that a
            // quick render does not flash it. Later clicks land while the
            // skeleton shows and must keep it, not flash each page bare.
            expect(barePages.length).toBeLessThanOrEqual(2);
        } finally {
            await session.page
                .evaluate(() => {
                    const probeWindow = window as IBarePageProbeWindow;
                    if (probeWindow.__evbBarePageProbe) {
                        probeWindow.__evbBarePageProbe.stopped = true;
                    }
                    delete probeWindow.__evbBarePageProbe;
                })
                .catch(() => undefined);
            await stopThrottle?.().catch(() => undefined);
            if (originalViewport) {
                await session.page.setViewport(originalViewport);
            }
        }
    }, 60_000);

    it('turns onto an already drawn next page without covering it with a skeleton', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        const originalViewport = session.page.viewport();
        let stopThrottle: (() => Promise<void>) | null = null;
        try {
            await session.page.setViewport({
                width: 1600,
                height: 1000,
            });
            await setFitWidthAndWaitForPage(session, 40);
            await requireWorkspaceCommand(session.page, 'handleToggleContinuousScroll');
            await waitForWorkspaceToolbarSnapshot(session.page, {continuousScroll: false});
            expect(await waitForVisiblePageCanvas(session, 40, 15_000)).toBe(true);
            const nextButton = await revealForPointer(session.page, '.page-controls button[aria-label^="Next Page"]');

            const coveredFrames: Array<{
                page: number;
                elapsedMs: number;
            }> = [];
            for (const target of [41, 42, 43]) {
                // Paged view draws the following page off screen; Next must
                // show that drawing, not a placeholder over it.
                await session.page.waitForFunction(
                    (pageNumber: number) => {
                        const container = document.querySelector<HTMLElement>(
                            `#pdf-viewer .page_container--buffered[data-page="${pageNumber}"]`,
                        );
                        const canvas = container?.querySelector('canvas');
                        return Boolean(container?.dataset.pageRaster && canvas && canvas.width > 0);
                    },
                    {timeout: 15_000},
                    target,
                );
                await session.page.evaluate((pageNumber: number) => {
                    const probe: IBarePageProbe = {
                        frames: [],
                        stopped: false,
                    };
                    (window as IBarePageProbeWindow).__evbBarePageProbe = probe;
                    const startedAt = performance.now();
                    const sample = () => {
                        if (probe.stopped) {
                            return;
                        }
                        const container = document.querySelector<HTMLElement>(`#pdf-viewer .page_container[data-page="${pageNumber}"]`);
                        // Off screen in the buffer, the page is not yet the reader's.
                        if (!container || container.classList.contains('page_container--buffered')) {
                            requestAnimationFrame(sample);
                            return;
                        }
                        const skeleton = container.querySelector<HTMLElement>('.document-page-skeleton');
                        const skeletonStyle = skeleton ? window.getComputedStyle(skeleton) : null;
                        const layer = container.querySelector<HTMLElement>('.page_canvas__render-layer');
                        const canvas = layer?.querySelector('canvas');
                        const covered = Boolean(
                            skeletonStyle && skeletonStyle.display !== 'none' && Number.parseFloat(skeletonStyle.opacity) > 0.01,
                        );
                        const drawn = Boolean(
                            layer && canvas && canvas.width > 0 && window.getComputedStyle(layer).visibility === 'visible',
                        );
                        // The page was drawn before the click: every frame shows that drawing.
                        probe.frames.push({
                            bare: covered || !drawn,
                            elapsedMs: performance.now() - startedAt,
                            page: pageNumber,
                        });
                        requestAnimationFrame(sample);
                    };
                    requestAnimationFrame(sample);
                }, target);
                // A slower machine stretches the gap between the page turn and
                // its text layer, which is when a skeleton covered the page.
                stopThrottle = await throttleRendererMainThread(session, 4);
                await session.page.mouse.click(nextButton.x, nextButton.y);
                await waitForToolbarCurrentPage(session, target);
                await session.page.waitForFunction(
                    (pageNumber: number) =>
                        Boolean(
                            document.querySelector(
                                `#pdf-viewer .page_container--rendered[data-page="${pageNumber}"]:not(.page_container--buffered)`,
                            ),
                        ),
                    {timeout: 15_000},
                    target,
                );
                await waitForAnimationFrames(session.page, 5);
                await stopThrottle();
                stopThrottle = null;
                const frames = await session.page.evaluate(() => {
                    const probe = (window as IBarePageProbeWindow).__evbBarePageProbe;
                    if (!probe) {
                        return [];
                    }
                    probe.stopped = true;
                    return probe.frames;
                });
                expect(frames.length).toBeGreaterThanOrEqual(5);
                coveredFrames.push(
                    ...frames
                        .filter((frame) => frame.bare)
                        .map((frame) => ({
                            page: target,
                            elapsedMs: Math.round(frame.elapsedMs),
                        })),
                );
            }

            expect(coveredFrames).toEqual([]);
        } finally {
            await session.page
                .evaluate(() => {
                    const probeWindow = window as IBarePageProbeWindow;
                    if (probeWindow.__evbBarePageProbe) {
                        probeWindow.__evbBarePageProbe.stopped = true;
                    }
                    delete probeWindow.__evbBarePageProbe;
                })
                .catch(() => undefined);
            await stopThrottle?.().catch(() => undefined);
            if (originalViewport) {
                await session.page.setViewport(originalViewport);
            }
        }
    }, 90_000);

    it('keeps page overlays mounted after jumping to page 100', async () => {
        const session = sessionFixture.getSession();
        if (!pageJumpReady || !pageJumpPdfPath) {
            throw new Error('Page-jump suite setup did not complete');
        }

        await delay(5_000);
        await jumpToPageAndWaitForCanvas(session, TARGET_PAGE);
        await delay(6_000);

        const visiblePages = await collectVisiblePageState(session);
        const navigationControls = await collectNavigationControlState(session);
        const virtualScrollGeometry = await collectVirtualScrollGeometry(session, TARGET_PAGE);
        const trace = await collectTrace(session);
        const blankVisiblePages = visiblePages.filter((page) => !page.hasCanvas || !page.renderedClass);
        const targetPageState = visiblePages.find((page) => page.page === TARGET_PAGE) ?? null;
        writeTraceArtifact({
            pdfPath: pageJumpPdfPath,
            targetPage: TARGET_PAGE,
            navigationControls,
            virtualScrollGeometry,
            visiblePages,
            targetPageState,
            blankVisiblePages,
            trace,
        });

        expect(targetPageState).not.toBeNull();
        expect(targetPageState?.topmost).toBe(true);
        expect(blankVisiblePages).toEqual([]);
    }, 60_000);
});

interface ISidebarNavigationFrame {
    ms: number;
    paneWidth: number;
    pageWidth: number | null;
    overflowPx: number;
    visiblePages: number[];
    toolbarText: string;
}

interface ISidebarNavigationProbeWindow extends Window {
    __sidebarNavigationFrames?: ISidebarNavigationFrame[];
    __sidebarNavigationSampling?: boolean;
    __sidebarThumbnailPoint?: {
        x: number;
        y: number;
    } | null;
    __sidebarThumbnailHunt?: {
        movingFrames: number;
        itemFramesWhileMoving: number;
        lastHit: string | null;
    };
}

describe('Electron E2E - thumbnail navigation while the sidebar opens', () => {
    const SIDEBAR_TARGET_PAGE = 120;
    const sessionFixture = createElectronE2ESessionFixture({
        sessionName: () => `e2e-sidebar-thumbnail-navigation-${Date.now()}`,
        timeoutMs: 180_000,
    });

    it('keeps outgoing pages at the new fit width and lands on the thumbnail promptly', async () => {
        const session = sessionFixture.getSession();
        const page = session.page;
        // The scenario clicks a thumbnail while the sliding sidebar narrows
        // the pane. A host that prefers reduced motion opens the sidebar in
        // one frame, so there is no narrowing to click into.
        await page.emulateMediaFeatures([
            {
                name: 'prefers-reduced-motion',
                value: 'no-preference',
            },
        ]);
        // A heavy scan makes each page raster slow, so the outgoing page is
        // still showing its pre-sidebar raster when the thumbnail is clicked.
        const pdfPath = await createLargeScannedFixturePdf(`sidebar-thumbnail-navigation-${Date.now()}.pdf`, 200, 0, 3);
        await openPdfInApp(page, pdfPath, 60_000);
        await waitForVisibleMountedPdfCanvases(page, 30_000);

        const readSidebarOpen = () =>
            page.evaluate(() =>
                [...document.querySelectorAll<HTMLElement>('[data-testid="document-sidebar"]')].some(
                    (element) => element.getBoundingClientRect().width > 10,
                ),
            );
        if (await readSidebarOpen()) {
            await clickVisibleToolbarButton(page, 'Toggle Sidebar');
            await page.waitForFunction(
                () =>
                    ![...document.querySelectorAll<HTMLElement>('[data-testid="document-sidebar"]')].some(
                        (element) => element.getBoundingClientRect().width > 10,
                    ),
                {timeout: 10_000},
            );
            // The slide is the wrapper's width transition: wait for it to end.
            await page.waitForFunction(
                () =>
                    !document
                        .querySelector<HTMLElement>('.sidebar-wrapper')
                        ?.getAnimations()
                        .some((animation) => animation.playState === 'running'),
                {timeout: 15_000},
            );
            await waitForVisibleMountedPdfCanvases(page, 30_000);
        }

        await page.evaluate(() => {
            const probe = window as ISidebarNavigationProbeWindow;
            const startedAt = performance.now();
            probe.__sidebarNavigationFrames = [];
            probe.__sidebarNavigationSampling = true;
            const sample = () => {
                const viewer = document.querySelector<HTMLElement>('[data-document-viewer-chassis-viewport], #pdf-viewer');
                if (viewer) {
                    const viewerRect = viewer.getBoundingClientRect();
                    const pages = [
                        ...viewer.querySelectorAll<HTMLElement>('.page_container[data-page]:not(.page_container--buffered)'),
                    ].filter((container) => {
                        const rect = container.getBoundingClientRect();
                        return rect.height > 0 && rect.bottom > viewerRect.top && rect.top < viewerRect.bottom;
                    });
                    probe.__sidebarNavigationFrames?.push({
                        ms: performance.now() - startedAt,
                        paneWidth: viewer.clientWidth,
                        pageWidth: pages[0]?.getBoundingClientRect().width ?? null,
                        overflowPx: viewer.scrollWidth - viewer.clientWidth,
                        visiblePages: pages.map((container) => Number(container.dataset.page)),
                        toolbarText: document.querySelector('.page-controls-display')?.textContent?.replace(/\s+/gu, '') ?? '',
                    });
                }
                if (probe.__sidebarNavigationSampling) {
                    window.requestAnimationFrame(sample);
                }
            };
            window.requestAnimationFrame(sample);
        });

        // Click while the pane is still narrowing, as soon as the thumbnail is
        // the element under the pointer. The slide lasts a few hundred ms, so
        // the rail scroll and the hit test run in the page on every frame
        // from the toggle click; a round trip per step can outlast the slide.
        await page.evaluate((target) => {
            const probe = window as ISidebarNavigationProbeWindow;
            probe.__sidebarThumbnailPoint = null;
            const huntState = {
                movingFrames: 0,
                itemFramesWhileMoving: 0,
                lastHit: null as string | null,
            };
            probe.__sidebarThumbnailHunt = huntState;
            const hunt = () => {
                // The slide is the wrapper's width transition, and a running
                // transition is the slide's own clock. A per-frame width step
                // would tie the check to the frame rate: at 60 fps the slide
                // moves the pane less than a step threshold in each frame.
                const paneMoving =
                    document
                        .querySelector<HTMLElement>('.sidebar-wrapper')
                        ?.getAnimations()
                        .some((animation) => animation.playState === 'running') === true;
                const item = document.querySelector<HTMLElement>(`[data-thumbnail-page="${target}"]`);
                // The rail reveals the current page while its rows are still
                // being measured, which resets an earlier scroll. Keep
                // scrolling toward the target until its row is mounted.
                const rail = document.querySelector<HTMLElement>('.pdf-thumbnails');
                if (!item && rail && rail.scrollHeight > rail.clientHeight) {
                    rail.scrollTop = rail.scrollHeight * ((target - 1) / 200);
                }
                huntState.movingFrames += paneMoving ? 1 : 0;
                if (item && paneMoving) {
                    huntState.itemFramesWhileMoving += 1;
                    // Centre the row by scrolling only the rail, as a wheel
                    // does. scrollIntoView would also scroll the clipped
                    // curtain sideways while it is narrower than the row,
                    // pulling its resizer inside the visible curtain and
                    // making the row jump back once the curtain is wide.
                    if (rail) {
                        const railRect = rail.getBoundingClientRect();
                        const rowRect = item.getBoundingClientRect();
                        rail.scrollTop += rowRect.top + rowRect.height / 2 - (railRect.top + railRect.height / 2);
                    }
                    const rect = item.getBoundingClientRect();
                    // The row's full centre may still be under the curtain
                    // when the click arrives. Aim at the middle of the part
                    // inside the curtain and left of its resizer, which the
                    // slide only moves away from.
                    const wrapper = item.closest('.sidebar-wrapper');
                    const curtain = wrapper?.getBoundingClientRect();
                    const resizer = wrapper?.querySelector('.sidebar-resizer')?.getBoundingClientRect();
                    const exposedLeft = Math.max(rect.left, curtain?.left ?? rect.left);
                    const exposedRight = Math.min(rect.right, curtain?.right ?? rect.right, resizer?.left ?? rect.right);
                    const point = {
                        x: (exposedLeft + exposedRight) / 2,
                        y: rect.top + rect.height / 2,
                    };
                    const hit = document.elementFromPoint(point.x, point.y);
                    huntState.lastHit = hit ? `${hit.tagName.toLowerCase()}.${String(hit.className)}` : null;
                    if (rect.height > 0 && item.contains(hit)) {
                        probe.__sidebarThumbnailPoint = point;
                        return;
                    }
                }
                window.requestAnimationFrame(hunt);
            };
            window.requestAnimationFrame(hunt);
        }, SIDEBAR_TARGET_PAGE);
        // The product slide is 0.2 s. A renderer that paints slowly, as hosted
        // runners do, finishes it between two frames, so the hunt never sees the
        // thumbnail under the moving pane. A 1 s slide spans several frames. The
        // slide's fallback timer reads the same token, so the viewer still
        // settles when the slide ends.
        await page.evaluate(() => {
            document.documentElement.style.setProperty('--app-transition-reorder-duration', '1s');
        });

        await clickVisibleToolbarButton(page, 'Toggle Sidebar');
        const thumbnailHandle = await page
            .waitForFunction(() => (window as ISidebarNavigationProbeWindow).__sidebarThumbnailPoint ?? null, {
                timeout: 10_000,
                polling: 'raf',
            })
            .catch(async (error: unknown) => {
                const hunt = await page.evaluate(() => (window as ISidebarNavigationProbeWindow).__sidebarThumbnailHunt ?? null);
                throw new Error(`No hittable thumbnail while the pane narrowed: ${JSON.stringify(hunt)}`, {cause: error});
            });
        const thumbnail = await thumbnailHandle.jsonValue();
        expect(thumbnail).not.toBeNull();
        const clickAtMs = await page.evaluate(() => {
            const frames = (window as ISidebarNavigationProbeWindow).__sidebarNavigationFrames ?? [];
            return frames.at(-1)?.ms ?? 0;
        });
        // The point was hit-tested while the pane was still narrowing; clicking
        // the moving thumbnail there is the input under test.
        await page.mouse.click(thumbnail!.x, thumbnail!.y);
        await page.waitForFunction(
            (target) => {
                const viewer = document.querySelector<HTMLElement>('[data-document-viewer-chassis-viewport], #pdf-viewer');
                const container = viewer?.querySelector<HTMLElement>(`.page_container[data-page="${target}"]`);
                if (!viewer || !container) {
                    return false;
                }
                const viewerRect = viewer.getBoundingClientRect();
                const rect = container.getBoundingClientRect();
                // The slide itself, not a class: the viewer no longer marks a resize.
                return (
                    rect.bottom > viewerRect.top &&
                    rect.top < viewerRect.bottom &&
                    !document
                        .querySelector('.sidebar-wrapper')
                        ?.getAnimations()
                        .some((animation) => animation.playState === 'running')
                );
            },
            {
                timeout: 10_000,
                polling: 'raf',
            },
            SIDEBAR_TARGET_PAGE,
        );
        await waitForAnimationFrames(page, 30);
        const frames = await page.evaluate(() => {
            const probe = window as ISidebarNavigationProbeWindow;
            probe.__sidebarNavigationSampling = false;
            return probe.__sidebarNavigationFrames ?? [];
        });

        const afterClick = frames.filter((frame) => frame.ms >= clickAtMs);
        const widthAtClick = afterClick[0]?.pageWidth ?? null;
        expect(widthAtClick).not.toBeNull();
        // The sidebar only ever narrows the pane, so no page may grow back
        // toward the width it had before the sidebar opened.
        const regrownFrames = afterClick.filter((frame) => frame.pageWidth !== null && frame.pageWidth > (widthAtClick ?? 0) + 1);
        const firstTargetFrame = afterClick.find((frame) => frame.visiblePages.includes(SIDEBAR_TARGET_PAGE));
        // Behavior contract R2: work that started before the navigation, here
        // the sidebar still sliding in, cannot move the destination away.
        const driftedFrames = afterClick
            .filter((frame) => firstTargetFrame !== undefined && frame.ms > firstTargetFrame.ms)
            .filter((frame) => !frame.visiblePages.includes(SIDEBAR_TARGET_PAGE))
            .map((frame) => ({
                ms: Math.round(frame.ms - clickAtMs),
                visiblePages: frame.visiblePages.slice(0, 3),
            }));
        const finalFrame = afterClick.at(-1);
        expect({
            driftedFrames: driftedFrames.slice(0, 3),
            regrownFrames: regrownFrames.slice(0, 3),
            targetVisibleAfterMs: firstTargetFrame ? Math.round(firstTargetFrame.ms - clickAtMs) : null,
        }).toEqual({
            driftedFrames: [],
            regrownFrames: [],
            targetVisibleAfterMs: expect.any(Number),
        });
        // Behavior contract R2: a thumbnail navigation is acknowledged, with
        // its destination on screen, within one second.
        expect(Math.round((firstTargetFrame?.ms ?? Infinity) - clickAtMs)).toBeLessThan(1_000);
        expect(finalFrame?.overflowPx ?? Infinity).toBeLessThanOrEqual(1);
        expect(finalFrame?.visiblePages).toContain(SIDEBAR_TARGET_PAGE);
        expect(finalFrame?.toolbarText).toContain(`${SIDEBAR_TARGET_PAGE}/`);
    }, 120_000);
});

describe('Electron E2E - reading point across a sidebar open and a window resize', () => {
    const SIDEBAR_TARGET_PAGE = 120;
    const sessionFixture = createElectronE2ESessionFixture({
        sessionName: () => `e2e-sidebar-centre-anchor-${Date.now()}`,
        timeoutMs: 180_000,
    });

    it('keeps the reading point at the viewport centre when the sidebar opens or the window shortens after a navigation', async () => {
        const session = sessionFixture.getSession();
        const page = session.page;
        const pdfPath = await createLargeScannedFixturePdf(`sidebar-centre-anchor-${Date.now()}.pdf`, 200, 0, 3);
        await openPdfInApp(page, pdfPath, 60_000);
        await waitForVisibleMountedPdfCanvases(page, 30_000);
        const readSidebarOpen = () =>
            page.evaluate(() =>
                [...document.querySelectorAll<HTMLElement>('[data-testid="document-sidebar"]')].some(
                    (element) => element.getBoundingClientRect().width > 10,
                ),
            );
        const clickSidebarToggle = () => clickVisibleToolbarButton(page, 'Toggle Sidebar');
        const waitForLayoutAtRest = async () => {
            await page.waitForFunction(
                () =>
                    !document
                        .querySelector('.sidebar-wrapper')
                        ?.getAnimations()
                        .some((animation) => animation.playState === 'running'),
                {timeout: 15_000},
            );
            await waitForAnimationFrames(page, 20);
        };
        // The document point under the viewport centre, in pixels from its page top.
        const readCentrePoint = () =>
            page.evaluate(() => {
                const viewer = document.querySelector<HTMLElement>('[data-document-viewer-chassis-viewport], #pdf-viewer');
                if (!viewer) {
                    return null;
                }
                const viewerRect = viewer.getBoundingClientRect();
                const centreY = viewerRect.top + viewer.clientHeight / 2;
                const container = [
                    ...viewer.querySelectorAll<HTMLElement>('.page_container[data-page]:not(.page_container--buffered)'),
                ].find((candidate) => {
                    const rect = candidate.getBoundingClientRect();
                    return rect.top <= centreY && rect.bottom >= centreY;
                });
                if (!container) {
                    return null;
                }
                const rect = container.getBoundingClientRect();
                return {
                    page: Number(container.dataset.page),
                    pageYFraction: (centreY - rect.top) / rect.height,
                    pageHeight: rect.height,
                };
            });
        if (await readSidebarOpen()) {
            await clickSidebarToggle();
            await waitForLayoutAtRest();
        }

        // A deliberate toolbar navigation, with the sidebar opened while the
        // viewer is still guarding that navigation's arrival.
        await clickFoundAsUser(
            page,
            () =>
                [...document.querySelectorAll<HTMLButtonElement>('button')].find(
                    (candidate) => /^\d+\/200$/u.test(candidate.textContent?.trim() ?? '') && candidate.getBoundingClientRect().width > 0,
                ),
            null,
            {description: 'page number field'},
        );
        const selectAllModifier = process.platform === 'darwin' ? 'Meta' : 'Control';
        await page.keyboard.down(selectAllModifier);
        await page.keyboard.press('a');
        await page.keyboard.up(selectAllModifier);
        await page.keyboard.type(String(SIDEBAR_TARGET_PAGE));
        await page.keyboard.press('Enter');
        await page.waitForFunction(
            (target) => {
                const viewer = document.querySelector<HTMLElement>('[data-document-viewer-chassis-viewport], #pdf-viewer');
                const container = viewer?.querySelector<HTMLElement>(`.page_container[data-page="${target}"]`);
                if (!viewer || !container) {
                    return false;
                }
                const viewerRect = viewer.getBoundingClientRect();
                const rect = container.getBoundingClientRect();
                return rect.top <= viewerRect.top + viewer.clientHeight / 2 && rect.bottom > viewerRect.top;
            },
            {
                timeout: 10_000,
                polling: 'raf',
            },
            SIDEBAR_TARGET_PAGE,
        );
        await waitForAnimationFrames(page, 30);

        const beforeSidebar = await readCentrePoint();
        expect(beforeSidebar?.page).toBe(SIDEBAR_TARGET_PAGE);
        await clickSidebarToggle();
        await waitForLayoutAtRest();
        const afterSidebar = await readCentrePoint();
        await delay(700);
        const afterSidebarLater = await readCentrePoint();

        // Behavior contract R3: a sidebar open keeps the page and the point at
        // the unobscured viewport centre, and the place does not change again.
        const driftPx = (from: typeof beforeSidebar, to: typeof beforeSidebar) =>
            from && to && from.page === to.page ? Math.round(Math.abs(to.pageYFraction - from.pageYFraction) * to.pageHeight) : Infinity;
        expect({
            sidebarDriftPx: driftPx(beforeSidebar, afterSidebar),
            laterDriftPx: driftPx(afterSidebar, afterSidebarLater),
        }).toEqual({
            sidebarDriftPx: expect.any(Number),
            laterDriftPx: 0,
        });
        expect(driftPx(beforeSidebar, afterSidebar)).toBeLessThanOrEqual(3);

        const windowSize = await page.evaluate(() => ({
            width: window.innerWidth,
            height: window.innerHeight,
        }));
        await session.command('windowResize', [windowSize.width, windowSize.height - 160]);
        await page.waitForFunction(
            (expectedHeight: number) => Math.abs(window.innerHeight - expectedHeight) < 2,
            {timeout: 20_000},
            windowSize.height - 160,
        );
        await waitForLayoutAtRest();
        const afterShorterWindow = await readCentrePoint();
        // R3 again: a shorter window keeps the centre point, not the top edge.
        expect(driftPx(afterSidebarLater, afterShorterWindow)).toBeLessThanOrEqual(3);
    }, 150_000);
});

interface IHeldPageRenderGate {
    closed: boolean;
    started: number;
    pending: number;
    cancelled: number;
    restore: () => void;
}

interface IGatedPdfPageProxy {
    pageNumber: number;
    render: (...args: unknown[]) => {
        promise: Promise<unknown>;
        onContinue: unknown;
    };
}

interface IGateProbeLoadingTask {
    destroy: () => Promise<void>;
    promise: Promise<{getPage: (pageNumber: number) => Promise<IGatedPdfPageProxy>}>;
}

interface IGatePdfjsLib {
    GlobalWorkerOptions: {workerSrc?: string};
    getDocument: (source: {data: Uint8Array}) => IGateProbeLoadingTask;
}

interface IPageRenderGateWindow extends Window {
    __evbHeldPageRenderGate?: IHeldPageRenderGate;
    pdfjsLib?: IGatePdfjsLib;
}

// While the gate is closed, a PDF.js render of the page never receives a
// continuation, so it stalls exactly like a stuck render until the viewer's
// own stage watchdog cancels it. Renders started after the gate opens run.
async function closePdfPageRenderGate(session: IElectronE2ESession, pageNumber: number) {
    await session.page.waitForFunction(() => typeof (window as IPageRenderGateWindow).pdfjsLib?.getDocument === 'function');
    await session.page.evaluate(async (targetPage: number) => {
        const gateWindow = window as IPageRenderGateWindow;
        const pdfjs = gateWindow.pdfjsLib;
        if (!pdfjs) {
            throw new Error('PDF.js is not loaded in the renderer');
        }
        // The global PDF.js does not always carry the worker configuration in
        // this page; use the worker URL the app configures for its own runtime
        // (app/services/pdfjs/viewerAssets.ts).
        if (!pdfjs.GlobalWorkerOptions.workerSrc) {
            pdfjs.GlobalWorkerOptions.workerSrc = new URL('/pdf/pdf.worker.min.mjs', document.baseURI).href;
        }
        const probe = pdfjs.getDocument({
            data: new TextEncoder().encode(
                [
                    '%PDF-1.4',
                    '1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj',
                    '2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj',
                    '3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 10 10]>>endobj',
                    'trailer<</Root 1 0 R>>',
                    '%%EOF',
                ].join('\n'),
            ),
        });
        const probePage = await (await probe.promise).getPage(1);
        const proxyPrototype = Object.getPrototypeOf(probePage) as IGatedPdfPageProxy;
        await probe.destroy();
        const originalRender = proxyPrototype.render;
        const gate: IHeldPageRenderGate = {
            closed: true,
            started: 0,
            pending: 0,
            cancelled: 0,
            restore: () => {
                proxyPrototype.render = originalRender;
            },
        };
        proxyPrototype.render = function (this: IGatedPdfPageProxy, ...args: unknown[]) {
            const task = originalRender.apply(this, args);
            if (!gate.closed || this.pageNumber !== targetPage) {
                return task;
            }
            gate.started += 1;
            gate.pending += 1;
            const withheldContinuation = () => {};
            Object.defineProperty(task, 'onContinue', {
                configurable: true,
                get: () => withheldContinuation,
                set: () => {},
            });
            task.promise.then(
                () => {
                    gate.pending -= 1;
                },
                () => {
                    gate.pending -= 1;
                    gate.cancelled += 1;
                },
            );
            return task;
        };
        gateWindow.__evbHeldPageRenderGate = gate;
    }, pageNumber);
}

async function readPdfPageRenderGate(session: IElectronE2ESession) {
    return session.page.evaluate(() => {
        const gate = (window as IPageRenderGateWindow).__evbHeldPageRenderGate;
        return gate
            ? {
                  cancelled: gate.cancelled,
                  pending: gate.pending,
                  started: gate.started,
              }
            : null;
    });
}

// Waits until the viewer has given up on every held render of the page: at
// least one was cancelled by the watchdog and no reattempt starts afterwards.
// Reattempts that never stop fail the test instead of holding it open.
async function waitForHeldPageRenderAbandoned(session: IElectronE2ESession) {
    const deadline = Date.now() + 120_000;
    while (Date.now() < deadline) {
        await session.page.waitForFunction(
            () => {
                const gate = (window as IPageRenderGateWindow).__evbHeldPageRenderGate;
                return Boolean(gate && gate.cancelled > 0 && gate.pending === 0);
            },
            {timeout: 40_000},
        );
        const settled = await readPdfPageRenderGate(session);
        await waitForAnimationFrames(session.page, 30);
        const after = await readPdfPageRenderGate(session);
        if (after?.started === settled?.started && after?.pending === 0) {
            return after;
        }
    }
    throw new Error(`Held page renders kept restarting: ${JSON.stringify(await readPdfPageRenderGate(session))}`);
}

async function openPdfPageRenderGate(session: IElectronE2ESession) {
    await session.page.evaluate(() => {
        const gateWindow = window as IPageRenderGateWindow;
        const gate = gateWindow.__evbHeldPageRenderGate;
        if (gate) {
            gate.closed = false;
            gate.restore();
        }
    });
}

async function readViewerPageOutcome(session: IElectronE2ESession, pageNumber: number) {
    return session.page.evaluate((targetPage: number) => {
        const host = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]');
        const chassis = host?.querySelector<HTMLElement>('.document-viewer-chassis') ?? null;
        const canvas =
            host?.querySelector<HTMLCanvasElement>(`#pdf-viewer .page_container[data-page="${String(targetPage)}"] .page_canvas canvas`) ??
            null;
        return {
            canvasHeight: canvas?.height ?? 0,
            canvasWidth: canvas?.width ?? 0,
            viewportLifecycle: chassis?.dataset.viewportLifecycle ?? null,
            visualPage: chassis?.dataset.viewportVisualPage ?? null,
            visualPresentation: chassis?.dataset.viewportVisualPresentation ?? null,
        };
    }, pageNumber);
}

describe('Electron E2E - deliberate navigation to a page whose buffer raster failed', () => {
    const sessionFixture = createElectronE2ESessionFixture({
        sessionName: () => `e2e-pdf-failed-buffer-raster-${Date.now()}`,
        timeoutMs: 180_000,
    });

    it('explains a permanently invalid page once and offers a working Retry', async () => {
        const session = sessionFixture.getSession();
        const warnings: string[] = [];
        const collectWarning = (message: {text(): string}) => {
            if (/Skipping page 2 render due to invalid/.test(message.text())) {
                warnings.push(message.text());
            }
        };
        session.page.on('console', collectWarning);
        try {
            await openPdfInApp(session.page, resolve('tests/fixtures/public-malformed-viewport.pdf'), 45_000);
            await clickVisibleToolbarButton(session.page, 'Next Page');
            const shown = await waitForVisiblePageOutcome(session, 2, 30_000, true);
            const outcome = {
                shown,
                warnings: warnings.length,
                ...(await readViewerPageOutcome(session, 2)),
            };
            mkdirSync(resolve('.devkit/rasterstall-r2'), {recursive: true});
            writeFileSync(resolve('.devkit/rasterstall-r2/malformed-outcome.json'), JSON.stringify(outcome, null, 2));
            await session.page.screenshot({path: resolve('.devkit/rasterstall-r2/malformed-outcome.png')});
            expect(shown, JSON.stringify(outcome)).toMatchObject({
                feedback: 'error',
                text: 'Unable to render this page',
            });
            const retry = () =>
                session.page.evaluate(
                    () =>
                        Array.from(document.querySelectorAll<HTMLButtonElement>('.app-toast-failure button')).filter(
                            (button) => button.textContent?.trim() === 'Retry',
                        ).length,
                );
            await expect.poll(retry, {timeout: 10_000}).toBe(1);
            const settledWarnings = warnings.length;
            await delay(2_000);
            expect(warnings).toHaveLength(settledWarnings);
            expect(warnings).toHaveLength(0);
            await clickFoundAsUser(
                session.page,
                () =>
                    Array.from(document.querySelectorAll<HTMLButtonElement>('.app-toast-failure button')).find(
                        (button) => button.textContent?.trim() === 'Retry',
                    ),
                undefined,
                {description: 'invalid page 2 Retry'},
            );
            expect(await waitForVisiblePageOutcome(session, 2, 10_000, true)).toMatchObject({
                feedback: 'error',
                text: 'Unable to render this page',
            });
            await expect.poll(retry, {timeout: 10_000}).toBe(1);
            const retriedWarnings = warnings.length;
            await delay(2_000);
            expect(warnings).toHaveLength(retriedWarnings);
            expect(await waitForVisiblePageOutcome(session, 2, 10_000, true)).toMatchObject({
                feedback: 'error',
                text: 'Unable to render this page',
            });
            await session.page.screenshot({path: resolve('.devkit/rasterstall-r2/malformed-outcome.png')});
            writeFileSync(
                resolve('.devkit/rasterstall-r2/malformed-outcome.json'),
                JSON.stringify(
                    {
                        ...outcome,
                        retryButtons: await retry(),
                        settledWarnings,
                        retriedWarnings,
                        finalWarnings: warnings.length,
                    },
                    null,
                    2,
                ),
            );
        } finally {
            session.page.off('console', collectWarning);
        }
    }, 90_000);

    it('renders a failed buffer raster after deliberate navigation', async () => {
        const session = sessionFixture.getSession();
        const pdfPath = await createLargeScannedFixturePdf(`failed-buffer-raster-${Date.now()}.pdf`, 4, 0);
        await enableBufferedPdfTrace(session);
        await closePdfPageRenderGate(session, 2);
        try {
            await openPdfInApp(session.page, pdfPath, 45_000);
            await waitForScannedFixturePageIdentity(session.page, 1, 20_000);
            // Page 2 is the buffer page below the first one. Its held raster
            // runs into the unchanged 15 s canvas-render watchdog.
            const gate = await waitForHeldPageRenderAbandoned(session);
            const timeouts = (await collectTrace(session))
                .filter(
                    (entry) =>
                        entry.event === 'pdf-render-supervisor-watchdog' &&
                        entry.payload.cause === 'page-stage-timeout' &&
                        (entry.payload.metadata as Record<string, unknown> | undefined)?.pageNumber === 2,
                )
                .map((entry) => entry.payload.metadata as Record<string, unknown>);
            expect(
                timeouts.map((metadata) => [metadata.stage, metadata.lane]),
                JSON.stringify({
                    gate,
                    timeouts,
                }),
            ).toContainEqual(['canvas-render', 'viewport-nearby']);
            expect(await readViewerPageOutcome(session, 2)).toMatchObject({
                canvasWidth: 0,
                canvasHeight: 0,
            });
        } finally {
            await openPdfPageRenderGate(session);
        }

        await clickVisibleButtonByAriaLabel(session, '.page-controls button[aria-label]', 'Next Page');
        const pageRendered = await waitForVisiblePageCanvas(session, 2, 15_000);
        const outcome = {
            ...(await readViewerPageOutcome(session, 2)),
            navigationExits: (await collectTrace(session))
                .filter((entry) => entry.event === 'navigation-await-visual-exit')
                .map((entry) => entry.payload.outcome),
            toolbarPage: (await getWorkspaceToolbarSnapshot(session.page))?.currentPage ?? null,
        };
        // R2: the destination of a deliberate navigation becomes visible.
        expect(pageRendered, JSON.stringify(outcome)).toBe(true);
        await waitForScannedFixturePageIdentity(session.page, 2, 5_000);
        // L2: the earlier stalled buffer raster is not a genuine failure of this page.
        expect(outcome, JSON.stringify(outcome)).toMatchObject({toolbarPage: 2});
        expect(outcome.viewportLifecycle, JSON.stringify(outcome)).not.toBe('failed');
        expect(outcome.visualPresentation, JSON.stringify(outcome)).not.toBe('error');
    }, 150_000);

    it('shows a page whose raster fails again during navigation, or explains it', async () => {
        const session = sessionFixture.getSession();
        const pdfPath = await createLargeScannedFixturePdf(`failed-buffer-raster-again-${Date.now()}.pdf`, 4, 0);
        await enableBufferedPdfTrace(session);
        await closePdfPageRenderGate(session, 2);
        try {
            await openPdfInApp(session.page, pdfPath, 45_000);
            await waitForScannedFixturePageIdentity(session.page, 1, 20_000);
            // Page 2's buffer raster runs into the unchanged 15 s canvas-render watchdog.
            await waitForHeldPageRenderAbandoned(session);

            // Page 2 keeps failing: the navigation's own raster stalls too,
            // until the viewer gives up on it.
            const buffered = await readPdfPageRenderGate(session);
            await clickVisibleButtonByAriaLabel(session, '.page-controls button[aria-label]', 'Next Page');
            await session.page.waitForFunction(
                (started: number) => ((window as IPageRenderGateWindow).__evbHeldPageRenderGate?.started ?? 0) > started,
                {timeout: 20_000},
                buffered?.started ?? 0,
            );
            await waitForHeldPageRenderAbandoned(session);

            // L2: by the settled deadline page 2 is painted, or the page itself
            // shows visible loading or error feedback.
            const shown = await waitForVisiblePageOutcome(session, 2, 10_000, true);
            const outcome = {
                shown,
                gate: await readPdfPageRenderGate(session),
                ...(await readViewerPageOutcome(session, 2)),
            };
            expect(shown, JSON.stringify(outcome)).not.toBeNull();
            // The file opened; only this page could not be drawn.
            expect(shown?.text, JSON.stringify(outcome)).not.toBe('Failed to open file');
        } finally {
            await openPdfPageRenderGate(session);
        }
    }, 150_000);

    it.each([
        {
            name: 'Retry',
            relayout: false,
        },
        {
            name: 'Retry after relayout',
            relayout: true,
        },
    ])(
        'redraws a failed first page on $name',
        async ({relayout}) => {
            const session = sessionFixture.getSession();
            const pdfPath = await createLargeScannedFixturePdf(`failed-first-page-${Date.now()}.pdf`, 4, 0);
            await enableBufferedPdfTrace(session);
            await closePdfPageRenderGate(session, 1);
            try {
                await triggerOpenPathInApp(session.page, pdfPath, 45_000);
                // Every attempt at page 1 runs into the 15 s canvas-render watchdog.
                await waitForHeldPageRenderAbandoned(session);

                // L2, C4: the page says why it is blank, the failure is told once
                // with a Retry, and the open is over: the document's controls work.
                const shown = await waitForVisiblePageOutcome(session, 1, 10_000, true);
                const toasts = await session.page.evaluate(() =>
                    Array.from(document.querySelectorAll<HTMLElement>('.app-toast-failure'), (toast) => ({
                        text: toast.innerText,
                        buttons: Array.from(toast.querySelectorAll('button'), (button) => button.textContent?.trim() ?? ''),
                    })),
                );
                const trace = await collectTrace(session);
                const outcome = {
                    shown,
                    toasts,
                    gate: await readPdfPageRenderGate(session),
                    timeouts: trace
                        .filter((entry) => entry.event === 'pdf-render-supervisor-watchdog' && entry.payload.cause === 'page-stage-timeout')
                        .map((entry) => (entry.payload.metadata as Record<string, unknown> | undefined)?.lane),
                    navigationExits: trace
                        .filter((entry) => entry.event === 'navigation-await-visual-exit')
                        .map((entry) => entry.payload.outcome),
                    ...(await readViewerPageOutcome(session, 1)),
                };
                await clickVisibleToolbarButton(session.page, 'Toggle Sidebar');
                expect((await getWorkspaceToolbarSnapshot(session.page))?.showSidebar, JSON.stringify(outcome)).toBe(true);
                await clickVisibleToolbarButton(session.page, 'Toggle Sidebar');
                expect(shown, JSON.stringify(outcome)).toMatchObject({
                    feedback: 'error',
                    text: 'Unable to render this page',
                });
                expect(
                    toasts.filter((toast) => toast.buttons.includes('Retry')),
                    JSON.stringify(outcome),
                ).toHaveLength(1);
                if (relayout) {
                    await session.command('windowResize', [960, 672]);
                    await waitForViewportQuiet(session.page);
                    await session.page.waitForFunction(
                        () => ((window as IPageRenderGateWindow).__evbHeldPageRenderGate?.pending ?? 0) > 0,
                        {timeout: 10_000},
                    );
                }
            } finally {
                await openPdfPageRenderGate(session);
            }

            await clickFoundAsUser(
                session.page,
                () =>
                    Array.from(document.querySelectorAll<HTMLButtonElement>('.app-toast-failure button')).find(
                        (button) => button.textContent?.trim() === 'Retry',
                    ),
                undefined,
                {description: 'page 1 Retry'},
            );
            const retryAt = Date.now();
            const painted = await waitForVisiblePageCanvas(session, 1, relayout ? 10_000 : 15_000);
            const retryOutcome = {
                relayout,
                elapsedMs: Date.now() - retryAt,
                painted,
                gate: await readPdfPageRenderGate(session),
                ...(await readViewerPageOutcome(session, 1)),
            };
            const evidence = resolve(process.cwd(), '.devkit/rasterstall-r3');
            mkdirSync(evidence, {recursive: true});
            writeFileSync(resolve(evidence, `retry-${relayout}-${process.pid}.json`), JSON.stringify(retryOutcome, null, 2));
            await session.page.screenshot({path: resolve(evidence, `retry-${relayout}-${process.pid}.png`)});
            expect(painted, JSON.stringify(retryOutcome)).toBe(true);
            await waitForScannedFixturePageIdentity(session.page, 1, 5_000);
            // The open itself recovers: its viewport reaches ready on the page.
            await session.page
                .waitForFunction(
                    () =>
                        document.querySelector<HTMLElement>(
                            '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .document-viewer-chassis',
                        )?.dataset.viewportLifecycle === 'ready',
                    {timeout: 10_000},
                )
                .catch(() => undefined);
            const recovered = await readViewerPageOutcome(session, 1);
            expect(recovered, JSON.stringify(recovered)).toMatchObject({
                viewportLifecycle: 'ready',
                visualPage: '1',
            });
            expect(recovered.visualPresentation, JSON.stringify(recovered)).not.toBe('error');
        },
        180_000,
    );
});

describe('Electron E2E - failed prefetch feedback', () => {
    const fixture = createElectronE2ESessionFixture({
        clean: true,
        restartBeforeEach: true,
        sessionName: () => `e2e-failed-prefetch-${Date.now()}`,
        extraEnv: {EVB_AUTOMATION_DEVICE_SCALE_FACTOR: '2'},
    });

    it('offers Retry when ordinary scrolling reveals a failed buffered page', async () => {
        const session = fixture.getSession();
        const pdfPath = await createMultiPageTextFixturePdf(`failed-prefetch-${Date.now()}.pdf`, 40);
        await session.page.waitForFunction(() => typeof (window as IPageRenderGateWindow).pdfjsLib?.getDocument === 'function');
        await session.page.evaluate(async () => {
            const pdfjs = (window as IPageRenderGateWindow).pdfjsLib;
            if (!pdfjs) {
                throw new Error('PDF.js is not loaded');
            }
            if (!pdfjs.GlobalWorkerOptions.workerSrc) {
                pdfjs.GlobalWorkerOptions.workerSrc = new URL('/pdf/pdf.worker.min.mjs', document.baseURI).href;
            }
            const task = pdfjs.getDocument({
                data: new TextEncoder().encode(
                    '%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 10 10]>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF',
                ),
            });
            const probe = await (await task.promise).getPage(1);
            const prototype: Pick<IPdfPage, 'getViewport'> = Object.getPrototypeOf(probe);
            await task.destroy();
            const original = prototype.getViewport;
            prototype.getViewport = function (this: IPdfPage, options) {
                const viewport = original.call(this, options);
                return this.pageNumber === 2 && options.scale !== 1
                    ? Object.assign(viewport, {
                          width: Infinity,
                          height: Infinity,
                      })
                    : viewport;
            };
            Reflect.set(window, '__restorePrefetchViewport', () => {
                prototype.getViewport = original;
            });
        });
        try {
            await openPdfInApp(session.page, pdfPath, 45_000);
            expect(await waitForVisiblePageCanvas(session, 1, 10_000)).toBe(true);
            await session.page.waitForFunction(
                () =>
                    document
                        .querySelector('.page_container[data-page="2"] .pdf-page-render-error')
                        ?.textContent?.includes('Unable to render this page'),
                {timeout: 10_000},
            );
            expect(
                await session.page.evaluate(
                    () =>
                        Array.from(document.querySelectorAll('.app-toast-failure button')).filter(
                            (button) => button.textContent?.trim() === 'Retry',
                        ).length,
                ),
            ).toBe(0);
        } finally {
            await session.page.evaluate(() => {
                const restore = Reflect.get(window, '__restorePrefetchViewport');
                if (typeof restore === 'function') {
                    restore();
                }
            });
        }
        const delta = await session.page.evaluate(() => {
            const viewport = document.querySelector<HTMLElement>('.editor-pane.is-active #pdf-viewer');
            const page = document.querySelector<HTMLElement>('.editor-pane.is-active .page_container[data-page="2"]');
            if (!viewport || !page) {
                throw new Error('Expected the buffered page near the viewport');
            }
            return page.getBoundingClientRect().top - viewport.getBoundingClientRect().top - 10;
        });
        await wheelPdfViewportAndWaitForSettlement(session.page, delta);
        await session.page.waitForFunction(
            () =>
                Array.from(document.querySelectorAll('.app-toast-failure button')).filter(
                    (button) => button.textContent?.trim() === 'Retry',
                ).length === 1,
            {timeout: 10_000},
        );
        await clickFoundAsUser(
            session.page,
            () =>
                Array.from(document.querySelectorAll<HTMLButtonElement>('.app-toast-failure button')).find(
                    (button) => button.textContent?.trim() === 'Retry',
                ),
            undefined,
            {description: 'revealed page Retry'},
        );
        expect(await waitForVisiblePageCanvas(session, 2, 10_000)).toBe(true);
        await session.page.waitForFunction(
            () =>
                document.querySelector('.page_container[data-page="2"] .text-layer')?.textContent?.includes('E2E Multi Page Fixture 2/40'),
            {timeout: 10_000},
        );
        const pixels = await session.page.evaluate(() => {
            const canvas = document.querySelector<HTMLCanvasElement>('.page_container[data-page="2"] .page_canvas canvas');
            const context = canvas?.getContext('2d');
            if (!canvas || !context) {
                throw new Error('Expected the recovered page canvas');
            }
            const data = context.getImageData(0, 0, canvas.width, canvas.height).data;
            let ink = 0;
            for (let index = 0; index < data.length; index += 128) {
                if (data[index + 3]! > 0 && Math.min(data[index]!, data[index + 1]!, data[index + 2]!) < 220) {
                    ink += 1;
                }
            }
            return {
                width: canvas.width,
                height: canvas.height,
                ink,
                dpr: devicePixelRatio,
            };
        });
        expect(pixels.dpr).toBe(2);
        expect(pixels.ink).toBeGreaterThan(16);
        const evidence = resolve(process.cwd(), '.devkit/rasterstall-r3');
        mkdirSync(evidence, {recursive: true});
        writeFileSync(resolve(evidence, `prefetch-${process.pid}.json`), JSON.stringify(pixels, null, 2));
        await session.page.screenshot({path: resolve(evidence, `prefetch-${process.pid}.png`)});
    }, 90_000);
});
