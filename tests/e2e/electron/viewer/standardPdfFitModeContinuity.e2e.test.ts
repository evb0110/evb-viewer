import { describe, expect, it } from 'vitest';
import { delay } from 'es-toolkit/promise';
import { clickAsUser } from '@tests/e2e/electron/helpers/userInput';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { createBlankFixturePdf, createCorruptPdfFixture, createMultiPageTextFixturePdf } from '@tests/e2e/electron/helpers/fixtures';
import type { IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import {
    clickVisibleToolbarButton,
    ensureSidebarOpen,
    goToPageViaToolbar,
    openPdfInApp,
    triggerOpenPathInApp,
    waitForPdfLoaded,
    waitForToolbarCurrentPage,
} from '@tests/e2e/electron/helpers/viewerCore';
import { evaluateInPage, waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import {
    getWorkspaceToolbarSnapshot,
    requireWorkspaceCommand,
    waitForWorkspaceToolbarSnapshot,
} from '@tests/e2e/electron/helpers/workspaceExpose';
import {
    findCommittedSurfaceCausalOpenViolations,
    type ICommittedSurfaceTrace,
    installCommittedSurfaceSampler,
    selectClaimedOpenTrace,
    stopCommittedSurfaceSampler,
    summarizeCommittedSurfaceTiming,
    waitForCommittedSurfaceSamples,
} from '@tests/e2e/electron/helpers/viewerCommittedSurfaceContract';
import { waitForAnimationFrames, wheelPdfViewportAndWaitForSettlement } from '@tests/e2e/electron/helpers/viewerVirtualizationContract';

const OPEN_TIMEOUT_MS = 60_000;
const SETTLE_TIMEOUT_MS = 30_000;
// 320 pages crosses the 256-page lazy geometry chunk boundary so the
// virtualized page track, deep-page navigation (page 270 in chunk 1), and
// non-linearized cross-reference table are exercised without generating 1,200
// identical pages on every PR run.
const DEEP_PDF_PAGE_COUNT = 320;
const PRIOR_PDF_PAGE_COUNT = 8;
const DEEP_PAGE = 270;
// Budgets measured on the deterministic fixture below, on a headless Linux
// runner under Xvfb, the slowest environment this lane runs in. Observed across
// runs: first page shell 1,787-3,585ms, first committed canvas 4,732-6,853ms,
// readiness after that canvas 0ms. Each budget keeps roughly half again as much
// room so an occluded renderer sampling at ~1s intervals cannot turn scheduling
// noise into a failure, while still rejecting the ~10.5s first-pixel delay from
// the report. The measured numbers, and the per-phase ledger that explains
// them, are printed on every run; tighten these when the lane gets a faster
// floor rather than leaving the slack unexamined.
const FIRST_USEFUL_PIXEL_BUDGET_MS = 10_000;
const FIRST_PAGE_SHELL_BUDGET_MS = 5_500;
const READY_AFTER_CANVAS_BUDGET_MS = 1_500;
// A full-page raster of a deep page at a user-chosen zoom is the slowest thing
// this suite waits for, and it competes with an Xvfb renderer that animates at
// about 1fps. Convergence itself is still asserted exactly; only the patience
// is generous.
const RENDER_SETTLE_TIMEOUT_MS = 45_000;

interface IVisibleSidebarSample {
    ownerTabId: string | null;
    ownsActiveHost: boolean;
    text: string;
}

interface IOpenGenerationFrame {
    activeTabId: string | null;
    elapsedMs: number;
    openSurfacePhase: string | null;
    openSurfacePresentation: string | null;
    totalPages: number | null;
    visibleSidebars: IVisibleSidebarSample[];
}

interface IFitProbeWindow {
    __evbOpenGenerationProbe?:
        | {
              frames: IOpenGenerationFrame[];
              stop: () => void;
          }
        | undefined;
}

async function readViewerAuthorityState(session: IElectronE2ESession) {
    return evaluateInPage(session.page, () => {
        const activeHost =
            document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]') ??
            document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
        const viewport = activeHost?.querySelector<HTMLElement>('#pdf-viewer') ?? null;
        const chassis = viewport?.closest<HTMLElement>('.document-viewer-chassis') ?? null;
        const viewportRect = viewport?.getBoundingClientRect() ?? null;
        const pages = Array.from(activeHost?.querySelectorAll<HTMLElement>('.page_container') ?? [])
            .map((container) => {
                const rect = container.getBoundingClientRect();
                return {
                    page: Number(container.dataset.page) || null,
                    rendered: container.classList.contains('page_container--rendered'),
                    visibleHeight: viewportRect ? Math.min(rect.bottom, viewportRect.bottom) - Math.max(rect.top, viewportRect.top) : 0,
                };
            })
            .filter((entry) => entry.page !== null && entry.visibleHeight > 0)
            .sort((left, right) => right.visibleHeight - left.visibleHeight);
        const toolbar =
            (
                window as {
                    __evbTestApi?: {
                        getActiveToolbarSnapshot?: () => {
                            currentPage?: number;
                            totalPages?: number;
                        } | null;
                    };
                }
            ).__evbTestApi?.getActiveToolbarSnapshot?.() ?? null;
        return {
            activeTabId: activeHost?.dataset.workspaceTabId ?? null,
            chassisCurrentPage: Number(chassis?.dataset.chassisCurrentPage) || null,
            committedPage: Number(chassis?.dataset.viewportCommittedPage) || null,
            hasStandardPdfSurface: Boolean(viewport),
            mostVisiblePage: pages[0]?.page ?? null,
            mostVisiblePageRendered: pages[0]?.rendered ?? false,
            observedPage: Number(chassis?.dataset.viewportObservedPage) || null,
            requestedPage: Number(chassis?.dataset.viewportRequestedPage) || null,
            scrollTop: viewport?.scrollTop ?? null,
            sidebarVisible: Boolean(activeHost?.querySelector('.sidebar-wrapper:not(.is-closed)')),
            toolbarPage: toolbar?.currentPage ?? null,
            totalPages: toolbar?.totalPages ?? null,
            viewportLifecycle: chassis?.dataset.viewportLifecycle ?? null,
        };
    });
}

async function readDocumentHostState(session: IElectronE2ESession, tabId: string | null) {
    return evaluateInPage(
        session.page,
        (targetTabId: string | null) => {
            const host =
                targetTabId === null
                    ? document.querySelector<HTMLElement>('.workspace-host[data-workspace-active="true"]')
                    : document.querySelector<HTMLElement>(`.workspace-host[data-workspace-tab-id="${targetTabId}"]`);
            const viewport = host?.querySelector<HTMLElement>('#pdf-viewer') ?? null;
            const chassis = host?.querySelector<HTMLElement>('.document-viewer-chassis') ?? null;
            const viewportRect = viewport?.getBoundingClientRect() ?? null;
            const pages = Array.from(host?.querySelectorAll<HTMLElement>('.page_container') ?? [])
                .map((container) => {
                    const rect = container.getBoundingClientRect();
                    return {
                        page: Number(container.dataset.page) || null,
                        visibleHeight: viewportRect ? Math.min(rect.bottom, viewportRect.bottom) - Math.max(rect.top, viewportRect.top) : 0,
                    };
                })
                .filter((entry) => entry.page !== null && entry.visibleHeight > 0)
                .sort((left, right) => right.visibleHeight - left.visibleHeight);
            const toolbar =
                (
                    window as {
                        __evbTestApi?: {
                            getActiveToolbarSnapshot?: () => {
                                currentPage?: number;
                                totalPages?: number;
                            } | null;
                        };
                    }
                ).__evbTestApi?.getActiveToolbarSnapshot?.() ?? null;
            return {
                committedPage: Number(chassis?.dataset.viewportCommittedPage) || null,
                hostActive: host?.dataset.workspaceActive === 'true',
                hostPresent: host !== null,
                mostVisiblePage: pages[0]?.page ?? null,
                pageContainerCount: host?.querySelectorAll('.page_container').length ?? 0,
                sidebarVisible: Boolean(host?.querySelector('.sidebar-wrapper:not(.is-closed)')),
                toolbarPage: toolbar?.currentPage ?? null,
                totalPages: toolbar?.totalPages ?? null,
            };
        },
        tabId,
    );
}

async function waitForFitSettlement(session: IElectronE2ESession, expectedPage: number) {
    await waitForFunctionInPage(
        session.page,
        (targetPage: number) => {
            const activeHost =
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]') ??
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const viewport = activeHost?.querySelector<HTMLElement>('#pdf-viewer') ?? null;
            const chassis = viewport?.closest<HTMLElement>('.document-viewer-chassis') ?? null;
            const container = activeHost?.querySelector<HTMLElement>(`.page_container[data-page="${String(targetPage)}"]`) ?? null;
            if (!viewport || !container) {
                return false;
            }
            const viewportRect = viewport.getBoundingClientRect();
            const rect = container.getBoundingClientRect();
            const visibleHeight = Math.min(rect.bottom, viewportRect.bottom) - Math.max(rect.top, viewportRect.top);
            return (
                chassis?.dataset.viewportLifecycle === 'ready' &&
                Number(chassis.dataset.viewportCommittedPage) === targetPage &&
                visibleHeight > Math.min(rect.height, viewportRect.height) / 2 &&
                container.classList.contains('page_container--rendered')
            );
        },
        { timeout: RENDER_SETTLE_TIMEOUT_MS },
        expectedPage,
    );
    await waitForAnimationFrames(session.page, 4);
}

/**
 * Free scrolling never mints a navigation intent, so the viewport session keeps
 * the last committed page and publishes an observed page instead. What has to
 * follow a physical scroll - and every fit change made from there - is the
 * semantic authority the toolbar and the pagination commands read: the chassis
 * current page, agreeing with the page actually rendered on screen.
 */
interface IPdfRenderTraceWindow {
    __pdfRenderTrace?: boolean;
    __pdfRenderTraceBuffer?: Array<{
        event: string;
        payload: Record<string, unknown>;
    }>;
    __getPdfRenderTrace?: () => Array<{
        event: string;
        payload: Record<string, unknown>;
    }>;
}

/**
 * The viewer's own navigation/viewport trace. Enabled for the fit assertions so
 * a settle failure reports which intent moved the viewport instead of only that
 * it ended somewhere else.
 */
async function enablePdfRenderTrace(session: IElectronE2ESession) {
    await evaluateInPage(session.page, () => {
        const traceWindow = window as Window & IPdfRenderTraceWindow;
        traceWindow.__pdfRenderTrace = true;
        traceWindow.__pdfRenderTraceBuffer = [];
    });
}

/**
 * The open phases the viewer already instruments, in the order the standard
 * Rust PDF open route runs them. Everything the report blamed for its
 * nine-second open lands in one of these stages, covering main-process
 * preflight and validation, reading the head and tail ranges, opening the Rust
 * engine document, parsing the cross-reference table of a non-linearized file,
 * committing document state, and the yield that lets the first frame paint.
 */
const OPEN_PHASE_SPANS = [
    {
        end: 'pdf-open-route-capability-end',
        phase: 'preflight-open-capability',
        start: 'pdf-open-route-start',
    },
    {
        end: 'pdf-open-visual-yield-end',
        phase: 'first-paint-yield',
        start: 'pdf-open-visual-yield-start',
    },
    {
        end: 'pdf-open-source-stat-end',
        phase: 'source-stat',
        start: 'pdf-open-source-stat-start',
    },
    {
        end: 'pdf-open-source-read-end',
        phase: 'source-read',
        start: 'pdf-open-source-read-start',
    },
    {
        end: 'pdf-open-validate-end',
        phase: 'parser-validation',
        start: 'pdf-open-validate-start',
    },
    {
        end: 'pdf-open-state-commit-end',
        phase: 'document-state-commit',
        start: 'pdf-open-state-commit-start',
    },
    {
        end: 'pdf-document-engine-open',
        phase: 'engine-open',
        start: 'pdf-open-state-commit-end',
    },
] as const;

/**
 * The phases whose absence would mean the open is no longer measurable by
 * phase. A slow open is only actionable if the trace still says which phase
 * consumed the time, so losing one of these is a regression in its own right.
 */
const REQUIRED_OPEN_PHASES = ['preflight-open-capability', 'parser-validation', 'engine-open', 'document-state-commit'] as const;

interface IOpenPhaseMeasurement {
    durationMs: number | null;
    endedAtMs: number | null;
    phase: string;
    startedAtMs: number | null;
}

interface IOpenPhaseLedger {
    firstCanvasMountedMs: number | null;
    firstRenderBeginMs: number | null;
    numPages: number | null;
    openStartWallTimeMs: number | null;
    phases: IOpenPhaseMeasurement[];
    /** True when the open origin was missing and every offset is unanchored. */
    routeStartMissing: boolean;
    unaccountedMs: number | null;
}

/**
 * Turns the viewer's open trace into a per-phase ledger measured from the
 * moment the open was claimed. `unaccountedMs` is the part of the wall clock to
 * the first mounted canvas that no instrumented phase explains, so a gap in the
 * instrumentation shows up as a number instead of hiding.
 */
async function readOpenPhaseLedger(session: IElectronE2ESession): Promise<IOpenPhaseLedger> {
    return evaluateInPage(
        session.page,
        (
            spans: ReadonlyArray<{
                end: string;
                phase: string;
                start: string;
            }>,
        ) => {
            const traceWindow = window as Window & IPdfRenderTraceWindow;
            const entries = traceWindow.__getPdfRenderTrace?.() ?? traceWindow.__pdfRenderTraceBuffer ?? [];
            const readTraceAt = (entry: { payload: Record<string, unknown> } | undefined) => {
                const value = entry?.payload.traceAtMs;
                return typeof value === 'number' ? value : null;
            };
            // The last open in the buffer is the one under test; a fixture may have
            // opened a previous document into the same trace.
            const openStartIndex = entries.map((entry) => entry.event).lastIndexOf('pdf-open-route-start');
            const openEntries = openStartIndex === -1 ? entries : entries.slice(openStartIndex);
            const openStartedAtMs = readTraceAt(openEntries[0]);
            const findEntry = (event: string) => openEntries.find((entry) => entry.event === event);
            const offsetOf = (event: string) => {
                const at = readTraceAt(findEntry(event));
                return at === null || openStartedAtMs === null ? null : Math.round(at - openStartedAtMs);
            };
            const phases = spans.map((span) => {
                const startEntry = findEntry(span.start);
                const endEntry = findEntry(span.end);
                const startedAt = readTraceAt(startEntry);
                const endedAt = readTraceAt(endEntry);
                // Some phases only report their own elapsed time on the end event,
                // because the start is on the far side of an await that the trace
                // does not mark.
                const reportedElapsed = endEntry?.payload.elapsedMs;
                const durationMs =
                    typeof reportedElapsed === 'number'
                        ? Math.round(reportedElapsed)
                        : startedAt !== null && endedAt !== null
                          ? Math.round(endedAt - startedAt)
                          : null;
                return {
                    durationMs,
                    endedAtMs: endedAt === null || openStartedAtMs === null ? null : Math.round(endedAt - openStartedAtMs),
                    phase: span.phase,
                    startedAtMs: startedAt === null || openStartedAtMs === null ? null : Math.round(startedAt - openStartedAtMs),
                };
            });
            const firstCanvasMountedMs = offsetOf('renderer-canvas-mounted');
            const measuredMs = phases.reduce((total, entry) => total + (entry.durationMs ?? 0), 0);
            const openStartWallTime = findEntry('pdf-open-direct-start')?.payload.wallTimeMs;
            const routeStartMissing = openStartIndex === -1;
            const resolvedPages = findEntry('pdf-document-engine-open')?.payload.numPages;
            return {
                firstCanvasMountedMs,
                firstRenderBeginMs: offsetOf('renderer-single-page-begin'),
                routeStartMissing,
                numPages: typeof resolvedPages === 'number' ? resolvedPages : null,
                openStartWallTimeMs: typeof openStartWallTime === 'number' ? openStartWallTime : null,
                phases,
                unaccountedMs: firstCanvasMountedMs === null ? null : Math.round(firstCanvasMountedMs - measuredMs),
            };
        },
        OPEN_PHASE_SPANS.map((span) => ({
            end: span.end,
            phase: span.phase,
            start: span.start,
        })),
    );
}

async function readPdfRenderTrace(session: IElectronE2ESession, limit: number) {
    return evaluateInPage(
        session.page,
        (max: number) => {
            const traceWindow = window as Window & IPdfRenderTraceWindow;
            const noise = ['raster-scheduler-snapshot', 'pdf-document-page-', 'renderer-single-page-', 'renderer-canvas-'];
            return (traceWindow.__getPdfRenderTrace?.() ?? traceWindow.__pdfRenderTraceBuffer ?? [])
                .filter((entry) => !noise.some((prefix) => entry.event.startsWith(prefix)))
                .slice(-max);
        },
        limit,
    );
}

/**
 * Unfiltered tail of the render trace. The filtered reader above drops the
 * per-page raster events, which are exactly the ones that say why a committed
 * canvas was released.
 */
async function readRawPdfRenderTrace(session: IElectronE2ESession, limit: number) {
    return evaluateInPage(
        session.page,
        (max: number) => {
            const traceWindow = window as Window & IPdfRenderTraceWindow;
            return (traceWindow.__getPdfRenderTrace?.() ?? traceWindow.__pdfRenderTraceBuffer ?? []).slice(-max);
        },
        limit,
    );
}

async function readWorkspaceTabState(session: IElectronE2ESession) {
    return evaluateInPage(session.page, () => ({
        activeTabId: document.querySelector<HTMLElement>('.tab-list .tab.is-active')?.dataset.tabId ?? null,
        tabIds: Array.from(document.querySelectorAll<HTMLElement>('.tab-list .tab[data-tab-id]')).map((tab) => tab.dataset.tabId ?? ''),
    }));
}

interface IDirectOpenRouteOutcome {
    available: boolean;
    error: string | null;
    opened: boolean | null;
}

/**
 * Opens a path through the app's own direct-open route and waits for that route
 * to finish with the file, rejection included. An invalid file may be refused
 * by the main-process preflight, or staged into a tab that is handed back when
 * the parser rejects it; both outcomes are inside this promise, so what follows
 * reads a settled shell instead of a shell sampled after a guessed delay.
 */
async function openPathAndAwaitRouteOutcome(session: IElectronE2ESession, path: string): Promise<IDirectOpenRouteOutcome> {
    return evaluateInPage(
        session.page,
        async (targetPath: string) => {
            const openWindow = Object.create(window) as {
                __allowRendererFileOpenForAutomation?: (value: string) => Promise<boolean>;
                __openFileDirect?: (value: string) => Promise<boolean>;
            };
            if (typeof openWindow.__allowRendererFileOpenForAutomation === 'function') {
                await openWindow.__allowRendererFileOpenForAutomation(targetPath);
            }
            const openFileDirect = openWindow.__openFileDirect;
            if (typeof openFileDirect !== 'function') {
                return {
                    available: false,
                    error: null,
                    opened: null,
                };
            }
            try {
                return {
                    available: true,
                    error: null,
                    opened: await openFileDirect(targetPath),
                };
            } catch (error) {
                return {
                    available: true,
                    error: String(error),
                    opened: null,
                };
            }
        },
        path,
    );
}

interface IOpenRouteCapabilitySpan {
    elapsedMs: number | null;
    ended: boolean;
    failed: boolean;
    started: boolean;
}

/**
 * The preflight span the open route reports for one path. A refused open has to
 * close its span too, otherwise the phase ledger of the next open measures from
 * an origin that was never terminated.
 */
async function readOpenRouteCapabilitySpan(session: IElectronE2ESession, path: string): Promise<IOpenRouteCapabilitySpan> {
    return evaluateInPage(
        session.page,
        (targetPath: string) => {
            const traceWindow = window as Window & IPdfRenderTraceWindow;
            const entries = (traceWindow.__getPdfRenderTrace?.() ?? traceWindow.__pdfRenderTraceBuffer ?? []).filter(
                (entry) => entry.payload.path === targetPath,
            );
            const end = entries.find((entry) => entry.event === 'pdf-open-route-capability-end');
            const elapsedMs = end?.payload.elapsedMs;
            return {
                elapsedMs: typeof elapsedMs === 'number' ? elapsedMs : null,
                ended: end !== undefined,
                failed: end?.payload.failed === true,
                started: entries.some((entry) => entry.event === 'pdf-open-route-start'),
            };
        },
        path,
    );
}

/**
 * No workspace in the shell is still claiming an open. The route promise above
 * already settled, so this can only fall back to true for a claim that is over.
 */
async function waitForNoWorkspaceOpening(session: IElectronE2ESession) {
    try {
        await waitForFunctionInPage(
            session.page,
            () => {
                const debugState = (
                    window as {
                        __evbTestApi?: {
                            collectWorkspaceDebugState?: () => {
                                workspaces: Array<{
                                    toolbarSnapshot: {
                                        hasPdf: boolean;
                                        initialVisualReady: boolean;
                                        hasOpenError: boolean;
                                    } | null;
                                }>;
                            } | null;
                        };
                    }
                ).__evbTestApi?.collectWorkspaceDebugState?.();
                return (
                    debugState !== undefined &&
                    debugState !== null &&
                    debugState.workspaces.every(
                        ({ toolbarSnapshot }) =>
                            !toolbarSnapshot?.hasPdf || toolbarSnapshot.initialVisualReady || toolbarSnapshot.hasOpenError,
                    )
                );
            },
            { timeout: SETTLE_TIMEOUT_MS },
        );
    } catch (error) {
        const stuckState = await evaluateInPage(session.page, () => {
            const debugState = (
                window as { __evbTestApi?: { collectWorkspaceDebugState?: () => unknown } }
            ).__evbTestApi?.collectWorkspaceDebugState?.();
            return JSON.stringify(debugState);
        });
        throw new Error(`A workspace still claims an open: ${stuckState}`, { cause: error });
    }
}

async function activateWorkspaceTabById(session: IElectronE2ESession, tabId: string) {
    await clickAsUser(session.page, `.tab-list .tab[data-tab-id="${tabId}"]`, { timeoutMs: 5_000 });
    await waitForFunctionInPage(
        session.page,
        (targetTabId: string) =>
            document.querySelector(`.workspace-host[data-workspace-tab-id="${targetTabId}"][data-workspace-active="true"]`) !== null,
        { timeout: OPEN_TIMEOUT_MS },
        tabId,
    );
}

async function waitForSemanticPageAuthority(session: IElectronE2ESession, expectedPage: number) {
    await waitForFunctionInPage(
        session.page,
        (targetPage: number) => {
            const activeHost =
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]') ??
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const viewport = activeHost?.querySelector<HTMLElement>('#pdf-viewer') ?? null;
            const chassis = viewport?.closest<HTMLElement>('.document-viewer-chassis') ?? null;
            const container = activeHost?.querySelector<HTMLElement>(`.page_container[data-page="${String(targetPage)}"]`) ?? null;
            if (!viewport || !chassis || !container) {
                return false;
            }
            const viewportRect = viewport.getBoundingClientRect();
            const mostVisiblePage =
                Array.from(activeHost?.querySelectorAll<HTMLElement>('.page_container') ?? [])
                    .map((candidate) => {
                        const rect = candidate.getBoundingClientRect();
                        return {
                            page: Number(candidate.dataset.page) || null,
                            visibleHeight: Math.min(rect.bottom, viewportRect.bottom) - Math.max(rect.top, viewportRect.top),
                        };
                    })
                    .filter((entry) => entry.page !== null && entry.visibleHeight > 0)
                    .sort((left, right) => right.visibleHeight - left.visibleHeight)[0]?.page ?? null;
            return (
                chassis.dataset.viewportLifecycle === 'ready' &&
                Number(chassis.dataset.chassisCurrentPage) === targetPage &&
                mostVisiblePage === targetPage &&
                container.classList.contains('page_container--rendered')
            );
        },
        { timeout: RENDER_SETTLE_TIMEOUT_MS },
        expectedPage,
    );
}

/**
 * What the virtualized page track is actually holding: which rows are mounted,
 * where the mounted window sits, and how the scroll offset relates to it. A
 * page that is semantically committed but visually absent looks identical to a
 * page that landed somewhere else unless this is sampled.
 */
async function readMountedPageWindow(session: IElectronE2ESession) {
    return evaluateInPage(session.page, () => {
        const activeHost =
            document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]') ??
            document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
        const viewport = activeHost?.querySelector<HTMLElement>('#pdf-viewer') ?? null;
        const containers = Array.from(activeHost?.querySelectorAll<HTMLElement>('.page_container') ?? []);
        const pages = containers
            .map((container) => Number(container.dataset.page) || null)
            .filter((page): page is number => page !== null)
            .sort((left, right) => left - right);
        const offsets = containers.map((container) => ({
            offsetTop: container.offsetTop,
            page: Number(container.dataset.page) || null,
            rendered: container.classList.contains('page_container--rendered'),
        }));
        return {
            mountedFirst: pages[0] ?? null,
            mountedLast: pages.at(-1) ?? null,
            mountedCount: pages.length,
            offsets: offsets.slice(0, 6),
            scrollHeight: viewport?.scrollHeight ?? null,
            scrollTop: viewport?.scrollTop ?? null,
            viewportHeight: viewport?.clientHeight ?? null,
        };
    });
}

/**
 * Same wait, but a failure reports what the viewer actually settled on instead
 * of only that it did not settle where the test asked. The wait is polled from
 * here rather than inside the page so the whole approach to settlement is on
 * record; a deep-page convergence failure is unreadable from a single
 * end-of-timeout snapshot.
 */
async function settleSemanticPageAuthority(session: IElectronE2ESession, expectedPage: number, label: string) {
    const samples: Array<{
        elapsedMs: number;
        mounted: Awaited<ReturnType<typeof readMountedPageWindow>>;
    }> = [];
    const startedAt = Date.now();
    const settled = waitForSemanticPageAuthority(session, expectedPage);
    let pending = true;
    void settled.then(
        () => {
            pending = false;
        },
        () => {
            pending = false;
        },
    );
    const sampler = (async () => {
        while (pending && Date.now() - startedAt < RENDER_SETTLE_TIMEOUT_MS) {
            await delay(1_000);
            if (!pending) {
                return;
            }
            try {
                samples.push({
                    elapsedMs: Date.now() - startedAt,
                    mounted: await readMountedPageWindow(session),
                });
            } catch {
                return;
            }
        }
    })();
    try {
        await settled;
    } catch (error) {
        await sampler;
        console.info(
            `[standard-pdf-semantic-settle-failure] ${JSON.stringify({
                authority: await readViewerAuthorityState(session),
                expectedPage,
                label,
                mountedSamples: samples.slice(-12),
                toolbar: await getWorkspaceToolbarSnapshot(session.page),
                trace: await readPdfRenderTrace(session, 120),
            })}`,
        );
        throw error;
    }
    await sampler;
}

async function startOpenGenerationProbe(session: IElectronE2ESession) {
    await evaluateInPage(session.page, () => {
        const probeWindow = window as Window & IFitProbeWindow;
        probeWindow.__evbOpenGenerationProbe?.stop();
        const startedAt = performance.now();
        const frames: IOpenGenerationFrame[] = [];
        // Sampled on a timer for the same reason as the fit probe: a hidden
        // window animates at about 1fps, which would let a stale sidebar sit on
        // screen for hundreds of milliseconds between samples.
        let sampleTimer = 0;
        let running = true;
        const isVisible = (element: HTMLElement | null) => {
            if (!element?.isConnected) {
                return false;
            }
            const rect = element.getBoundingClientRect();
            const style = window.getComputedStyle(element);
            return (
                rect.width > 4 &&
                rect.height > 4 &&
                style.display !== 'none' &&
                style.visibility !== 'hidden' &&
                Number(style.opacity || '1') > 0
            );
        };
        const sample = () => {
            if (!running) {
                return;
            }
            const activeHost = document.querySelector<HTMLElement>('.workspace-host[data-workspace-active="true"]');
            const viewport = activeHost?.querySelector<HTMLElement>('#pdf-viewer') ?? null;
            const chassis = activeHost?.querySelector<HTMLElement>('.document-viewer-chassis') ?? null;
            const visibleSidebars = Array.from(document.querySelectorAll<HTMLElement>('.sidebar-wrapper'))
                .filter(isVisible)
                .map((wrapper): IVisibleSidebarSample => {
                    const host = wrapper.closest<HTMLElement>('.workspace-host');
                    return {
                        ownerTabId: host?.dataset.workspaceTabId ?? null,
                        ownsActiveHost: host === activeHost,
                        text: wrapper.textContent?.trim().slice(0, 120) ?? '',
                    };
                });
            frames.push({
                activeTabId: activeHost?.dataset.workspaceTabId ?? null,
                elapsedMs: Math.round(performance.now() - startedAt),
                openSurfacePhase: viewport?.dataset.openSurfacePhase ?? null,
                openSurfacePresentation: chassis?.dataset.openSurfacePresentation ?? null,
                totalPages:
                    Number(
                        (
                            window as { __evbTestApi?: { getActiveToolbarSnapshot?: () => { totalPages?: number } | null } }
                        ).__evbTestApi?.getActiveToolbarSnapshot?.()?.totalPages ?? 0,
                    ) || null,
                visibleSidebars,
            });
        };
        probeWindow.__evbOpenGenerationProbe = {
            frames,
            stop: () => {
                running = false;
                window.clearInterval(sampleTimer);
            },
        };
        sampleTimer = window.setInterval(sample, 16);
    });
}

async function stopOpenGenerationProbe(session: IElectronE2ESession) {
    return evaluateInPage(session.page, () => {
        const probeWindow = window as Window & IFitProbeWindow;
        const probe = probeWindow.__evbOpenGenerationProbe;
        probe?.stop();
        probeWindow.__evbOpenGenerationProbe = undefined;
        return probe?.frames ?? [];
    });
}

/**
 * `committed` also requires the chassis render/viewport fences to name the
 * anchor page, which only a navigation command mints. After free scrolling the
 * page is owned semantically rather than by a committed fence, so those rounds
 * settle on `semantic`.
 */
type TFitSettleMode = 'committed' | 'semantic';

async function alternateFitAndAssertConvergence(
    session: IElectronE2ESession,
    anchorPage: number,
    rounds: number,
    settleMode: TFitSettleMode = 'committed',
) {
    const observations: Array<{
        chassisCurrentPage: number | null;
        committedPage: number | null;
        mode: 'width' | 'height';
        mostVisiblePage: number | null;
        round: number;
        toolbarPage: number | null;
    }> = [];
    for (let round = 0; round < rounds; round += 1) {
        const mode = round % 2 === 0 ? 'height' : 'width';
        const command = mode === 'height' ? 'handleFitHeight' : 'handleFitWidth';
        await requireWorkspaceCommand(session.page, command);
        try {
            await (settleMode === 'committed'
                ? waitForFitSettlement(session, anchorPage)
                : waitForSemanticPageAuthority(session, anchorPage));
        } catch (error) {
            console.info(
                `[standard-pdf-fit-settle-failure] ${JSON.stringify({
                    anchorPage,
                    authority: await readViewerAuthorityState(session),
                    command,
                    observations,
                    round,
                    trace: await readPdfRenderTrace(session, 120),
                })}`,
            );
            throw error;
        }
        const authority = await readViewerAuthorityState(session);
        const toolbar = await getWorkspaceToolbarSnapshot(session.page);
        observations.push({
            chassisCurrentPage: authority.chassisCurrentPage,
            committedPage: authority.committedPage,
            mode,
            mostVisiblePage: authority.mostVisiblePage,
            round,
            toolbarPage: toolbar?.currentPage ?? null,
        });
    }
    return observations;
}

/** Reads the rendered surface used by the mixed-size geometry replay. */

/** The real fit inputs behind a presentation sample, reported with any mismatch. */

/**
 * A sidebar drag, slide or tab transition holds the chassis in its layout
 * resize, but the wrapper's CSS width transition also runs when a returning tab
 * restores its width without a slide. The sample is taken only after both end,
 * with the wrapper at its authored width, and the viewport session is ready
 * with page 1 rendered, so it reads a finished fit.
 */

// A press on the resizer and a release where it was pressed, as a person
// clicks it without dragging.

describe('standard PDF.js fit-mode continuity', () => {
    const sessionFixture = createElectronE2ESessionFixture({
        sessionName: () => `e2e-standard-pdf-fit-${Date.now()}`,
        timeoutMs: 180_000,
    });

    it('keeps page, viewport authority, and toolbar converged across repeated fit changes', async () => {
        const session = sessionFixture.getSession();
        await session.page.setViewport({
            deviceScaleFactor: 1,
            height: 900,
            width: 1_440,
        });

        const deepPdfPath = await createMultiPageTextFixturePdf(`standard-pdf-fit-deep-${Date.now()}.pdf`, DEEP_PDF_PAGE_COUNT);

        // The trace has to be armed before the open is claimed: the phases that
        // decide the first-useful-pixel time all run before the first canvas.
        await enablePdfRenderTrace(session);
        await installCommittedSurfaceSampler(session.page);
        // The sampler is an animation-frame loop inside the page. These tests
        // share one Electron session, so an open that fails or times out here
        // would otherwise leave it sampling for the rest of the file and
        // compete with every test that follows.
        let openTrace: ICommittedSurfaceTrace = {
            errors: [],
            frames: [],
        };
        try {
            await openPdfInApp(session.page, deepPdfPath, OPEN_TIMEOUT_MS);
            await waitForPdfLoaded(session.page, OPEN_TIMEOUT_MS);
            await waitForCommittedSurfaceSamples(session.page, {
                kind: 'committed-canvas',
                minimumSamples: 12,
            });
        } finally {
            openTrace = selectClaimedOpenTrace(await stopCommittedSurfaceSampler(session.page));
        }
        const openTiming = summarizeCommittedSurfaceTiming(openTrace);
        const openPhaseLedger = await readOpenPhaseLedger(session);
        console.info(`[standard-pdf-open] ${JSON.stringify(openTiming)}`);
        // The phase ledger is the answer to "which part of the open was slow?".
        // Printed on every run so a budget miss arrives with its own cause.
        console.info(`[standard-pdf-open-phases] ${JSON.stringify(openPhaseLedger)}`);
        expect(openPhaseLedger.numPages, JSON.stringify(openPhaseLedger)).toBe(DEEP_PDF_PAGE_COUNT);
        // Without the open origin every offset below is measured from whatever
        // happened to be first in the buffer, so the ledger would be fiction.
        expect(openPhaseLedger.routeStartMissing, JSON.stringify(openPhaseLedger)).toBe(false);
        const measuredPhases = new Set(openPhaseLedger.phases.filter((entry) => entry.durationMs !== null).map((entry) => entry.phase));
        // Losing a phase measurement is a regression too: a nine-second open is
        // only actionable while the trace still attributes the time.
        for (const phase of REQUIRED_OPEN_PHASES) {
            expect(measuredPhases.has(phase), `open phase '${phase}' was not measured: ${JSON.stringify(openPhaseLedger)}`).toBe(true);
        }
        const openViolations = findCommittedSurfaceCausalOpenViolations(openTrace, {
            maxFirstCanvasMs: FIRST_USEFUL_PIXEL_BUDGET_MS,
            maxFirstPageShellMs: FIRST_PAGE_SHELL_BUDGET_MS,
            maxReadyAfterCanvasMs: READY_AFTER_CANVAS_BUDGET_MS,
            requirePageShell: false,
            allowDeferredOpening: true,
        });
        // Asserted at the end of this test: a missed opening budget is a real
        // failure, but it must not hide whether the fit contract below held.
        // The measurement itself is printed above on every run.

        const routing = await readViewerAuthorityState(session);
        expect(routing.hasStandardPdfSurface).toBe(true);

        await ensureSidebarOpen(session.page, OPEN_TIMEOUT_MS);
        await goToPageViaToolbar(session.page, DEEP_PAGE);
        await waitForToolbarCurrentPage(session.page, DEEP_PAGE, SETTLE_TIMEOUT_MS);
        await waitForFitSettlement(session, DEEP_PAGE);
        // Reset the buffer so a fit settle failure reports the fit round rather
        // than the opening trace that already served its purpose above.
        await enablePdfRenderTrace(session);

        const sidebarOpenObservations = await alternateFitAndAssertConvergence(session, DEEP_PAGE, 4);
        for (const observation of sidebarOpenObservations) {
            expect(observation, JSON.stringify(sidebarOpenObservations)).toMatchObject({
                chassisCurrentPage: DEEP_PAGE,
                committedPage: DEEP_PAGE,
                mostVisiblePage: DEEP_PAGE,
                toolbarPage: DEEP_PAGE,
            });
        }

        await clickVisibleToolbarButton(session.page, 'Next Page');
        await waitForToolbarCurrentPage(session.page, DEEP_PAGE + 1, SETTLE_TIMEOUT_MS);
        await clickVisibleToolbarButton(session.page, 'Previous Page');
        await waitForToolbarCurrentPage(session.page, DEEP_PAGE, SETTLE_TIMEOUT_MS);
        await waitForFitSettlement(session, DEEP_PAGE);

        // Sidebar closed: presentation must not change the fit contract.
        await requireWorkspaceCommand(session.page, 'handleToggleSidebar');
        await waitForWorkspaceToolbarSnapshot(session.page, { showSidebar: false }, { timeoutMs: SETTLE_TIMEOUT_MS });
        await waitForFunctionInPage(
            session.page,
            () => {
                const activeHost =
                    document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]') ??
                    document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
                const sidebar = activeHost?.querySelector<HTMLElement>('.sidebar-wrapper') ?? null;
                return (
                    sidebar?.classList.contains('is-closed') === true &&
                    sidebar.hasAttribute('inert') &&
                    sidebar.getAttribute('aria-hidden') === 'true' &&
                    sidebar.getBoundingClientRect().width <= 0.5
                );
            },
            { timeout: SETTLE_TIMEOUT_MS },
        );
        await waitForFitSettlement(session, DEEP_PAGE);

        const sidebarClosedObservations = await alternateFitAndAssertConvergence(session, DEEP_PAGE, 4);
        for (const observation of sidebarClosedObservations) {
            expect(observation, JSON.stringify(sidebarClosedObservations)).toMatchObject({
                chassisCurrentPage: DEEP_PAGE,
                committedPage: DEEP_PAGE,
                mostVisiblePage: DEEP_PAGE,
                toolbarPage: DEEP_PAGE,
            });
        }

        // A physical scroll still owns the viewport. The fit re-anchor must not
        // have made layout-generated and user-generated scroll interchangeable.
        const beforeScroll = await readViewerAuthorityState(session);
        let afterScroll = beforeScroll;
        for (let attempt = 0; attempt < 5 && afterScroll.mostVisiblePage === beforeScroll.mostVisiblePage; attempt += 1) {
            const wheel = await wheelPdfViewportAndWaitForSettlement(session.page, 1_200, SETTLE_TIMEOUT_MS);
            expect(wheel.scrollEventCount).toBeGreaterThan(0);
            await waitForAnimationFrames(session.page, 2);
            afterScroll = await readViewerAuthorityState(session);
        }
        console.info(
            `[standard-pdf-physical-scroll] ${JSON.stringify({
                afterScroll,
                beforeScroll,
            })}`,
        );

        expect(
            afterScroll.mostVisiblePage,
            JSON.stringify({
                afterScroll,
                beforeScroll,
            }),
        ).not.toBe(beforeScroll.mostVisiblePage);
        const scrolledPage = afterScroll.mostVisiblePage!;
        await settleSemanticPageAuthority(session, scrolledPage, 'after-physical-scroll');
        const scrolledAuthority = await readViewerAuthorityState(session);
        const scrolledToolbar = await getWorkspaceToolbarSnapshot(session.page);
        // The wheel, not the last fit command, now decides which page the
        // viewer is on: authority, screen, and toolbar all name the scrolled
        // page while the fit-owned page is left behind.
        expect(
            {
                chassisCurrentPage: scrolledAuthority.chassisCurrentPage,
                mostVisiblePage: scrolledAuthority.mostVisiblePage,
                toolbarPage: scrolledToolbar?.currentPage ?? null,
            },
            JSON.stringify({
                beforeScroll,
                scrolledAuthority,
                scrolledToolbar,
            }),
        ).toEqual({
            chassisCurrentPage: scrolledPage,
            mostVisiblePage: scrolledPage,
            toolbarPage: scrolledPage,
        });
        // Stale fit authority must be gone: the fits that follow settle on the
        // scrolled page instead of dragging the viewer back to DEEP_PAGE or
        // reinterpreting the old pixel offset against the new page metrics.
        const afterScrollFit = await alternateFitAndAssertConvergence(session, scrolledPage, 2, 'semantic');
        for (const observation of afterScrollFit) {
            expect(observation, JSON.stringify(afterScrollFit)).toMatchObject({
                chassisCurrentPage: scrolledPage,
                mostVisiblePage: scrolledPage,
                toolbarPage: scrolledPage,
            });
        }

        // Pagination continues from the scrolled page, and the command path
        // recommits the viewport there rather than at the pre-scroll page.
        await clickVisibleToolbarButton(session.page, 'Next Page');
        await waitForToolbarCurrentPage(session.page, scrolledPage + 1, SETTLE_TIMEOUT_MS);
        await waitForFitSettlement(session, scrolledPage + 1);
        await clickVisibleToolbarButton(session.page, 'Previous Page');
        await waitForToolbarCurrentPage(session.page, scrolledPage, SETTLE_TIMEOUT_MS);
        await waitForFitSettlement(session, scrolledPage);
        const afterPagination = await readViewerAuthorityState(session);
        expect(afterPagination, JSON.stringify(afterPagination)).toMatchObject({
            chassisCurrentPage: scrolledPage,
            committedPage: scrolledPage,
            mostVisiblePage: scrolledPage,
            toolbarPage: scrolledPage,
        });

        expect(
            openViolations,
            JSON.stringify({
                openTiming,
                openViolations,
            }),
        ).toEqual([]);
    });

    it('hands the sidebar to the opening document and keeps an invalid open recoverable', async () => {
        const session = sessionFixture.getSession();
        await session.page.setViewport({
            deviceScaleFactor: 1,
            height: 900,
            width: 1_440,
        });

        const priorPdfPath = await createBlankFixturePdf(`standard-pdf-prior-${Date.now()}.pdf`, PRIOR_PDF_PAGE_COUNT);
        const deepPdfPath = await createMultiPageTextFixturePdf(`standard-pdf-open-deep-${Date.now()}.pdf`, DEEP_PDF_PAGE_COUNT);

        await openPdfInApp(session.page, priorPdfPath, OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page, OPEN_TIMEOUT_MS);
        await goToPageViaToolbar(session.page, 4);
        await waitForToolbarCurrentPage(session.page, 4, SETTLE_TIMEOUT_MS);

        // Precondition for the handoff: the previous document really is showing
        // its sidebar when the next open is triggered.
        const beforeOpen = await readViewerAuthorityState(session);
        expect(beforeOpen.sidebarVisible, JSON.stringify(beforeOpen)).toBe(true);

        // This is the reported case: a second open claimed while a document is
        // already mounted. Measure it by phase too, because the report timed
        // this open, not a cold one.
        await enablePdfRenderTrace(session);
        await startOpenGenerationProbe(session);
        // Same contract as the fit probe: the sampler is a page interval, so it
        // is stopped even if the open never reaches the state asserted below.
        let openFrames: IOpenGenerationFrame[] = [];
        try {
            await triggerOpenPathInApp(session.page, deepPdfPath, OPEN_TIMEOUT_MS);
            await waitForFunctionInPage(
                session.page,
                (expectedTotal: number) =>
                    (
                        window as { __evbTestApi?: { getActiveToolbarSnapshot?: () => { totalPages?: number } | null } }
                    ).__evbTestApi?.getActiveToolbarSnapshot?.()?.totalPages === expectedTotal,
                { timeout: OPEN_TIMEOUT_MS },
                DEEP_PDF_PAGE_COUNT,
            );
            await waitForPdfLoaded(session.page, OPEN_TIMEOUT_MS);
            await waitForFitSettlement(session, 1);
            await waitForAnimationFrames(session.page, 5);
        } finally {
            openFrames = await stopOpenGenerationProbe(session);
        }
        const secondOpenPhaseLedger = await readOpenPhaseLedger(session);
        console.info(`[standard-pdf-second-open-phases] ${JSON.stringify(secondOpenPhaseLedger)}`);
        expect(secondOpenPhaseLedger.numPages, JSON.stringify(secondOpenPhaseLedger)).toBe(DEEP_PDF_PAGE_COUNT);
        expect(secondOpenPhaseLedger.routeStartMissing, JSON.stringify(secondOpenPhaseLedger)).toBe(false);

        expect(openFrames.length).toBeGreaterThan(10);
        // Phase breakdown for the open: when each open-surface phase was first
        // observed, measured from the moment the open was triggered. This is
        // what says whether a slow open is spent before geometry, between
        // geometry and the first canvas, or after it.
        const phaseFirstObservedMs: Record<string, number> = {};
        for (const frame of openFrames) {
            if (frame.openSurfacePhase !== null && !(frame.openSurfacePhase in phaseFirstObservedMs)) {
                phaseFirstObservedMs[frame.openSurfacePhase] = frame.elapsedMs;
            }
        }
        console.info(
            `[standard-pdf-open-generation] ${JSON.stringify({
                frameCount: openFrames.length,
                phaseFirstObservedMs,
                phases: [...new Set(openFrames.map((frame) => frame.openSurfacePhase))],
                sampleSpanMs: openFrames.at(-1)?.elapsedMs ?? 0,
                sidebarFrames: openFrames.filter((frame) => frame.visibleSidebars.length > 0).slice(0, 6),
            })}`,
        );
        const transitionPhases = new Set(['pending', 'geometry-committed', 'canvas-committed', 'viewport-committed']);
        // The reported defect: the previous document's outline stayed on screen
        // under the new tab's title. A sidebar that does not belong to the host
        // the workspace is presenting mixes two document identities, whatever
        // the open surface is doing.
        const foreignSidebarFrames = openFrames.filter((frame) => frame.visibleSidebars.some((sidebar) => !sidebar.ownsActiveHost));
        expect(foreignSidebarFrames, JSON.stringify(foreignSidebarFrames.slice(0, 8))).toEqual([]);
        // And no sidebar at all - not even the claiming document's own - may be
        // presented before that document owns a committed visual surface.
        const staleSidebarFrames = openFrames.filter(
            (frame) => frame.openSurfacePhase !== null && transitionPhases.has(frame.openSurfacePhase) && frame.visibleSidebars.length > 0,
        );
        expect(staleSidebarFrames, JSON.stringify(staleSidebarFrames.slice(0, 8))).toEqual([]);

        // The new document owns its own sidebar preference. Opening it must
        // leave the sidebar usable rather than wedged behind a stale claim.
        await ensureSidebarOpen(session.page, OPEN_TIMEOUT_MS);

        await goToPageViaToolbar(session.page, DEEP_PAGE);
        await waitForToolbarCurrentPage(session.page, DEEP_PAGE, SETTLE_TIMEOUT_MS);
        try {
            await waitForFitSettlement(session, DEEP_PAGE);
        } catch (error) {
            throw new Error(
                `The deep page never settled: ${JSON.stringify({
                    authority: await readViewerAuthorityState(session),
                    chassis: await session.page.evaluate(() => ({
                        ...document.querySelector<HTMLElement>('.editor-pane.is-active .document-viewer-chassis')?.dataset,
                    })),
                    trace: await readRawPdfRenderTrace(session, 120),
                })}`,
                { cause: error },
            );
        }

        // An invalid staged open must leave the document the user already had
        // exactly where they left it. The app stages an open into a tab of its
        // own, so the rejected file must not take the previous tab, its page,
        // or its sidebar with it.
        const beforeInvalid = await readViewerAuthorityState(session);
        const documentTabId = beforeInvalid.activeTabId;
        expect(documentTabId).not.toBeNull();
        const invalidPath = createCorruptPdfFixture(`standard-pdf-invalid-${Date.now()}.pdf`);
        const invalidOpenOutcome = await openPathAndAwaitRouteOutcome(session, invalidPath);
        expect(invalidOpenOutcome.available, JSON.stringify(invalidOpenOutcome)).toBe(true);
        await waitForNoWorkspaceOpening(session);
        await waitForAnimationFrames(session.page, 5);

        // Whichever way the file was refused, the open it claimed is accounted
        // for by phase rather than left as an open-ended span.
        const invalidRouteSpan = await readOpenRouteCapabilitySpan(session, invalidPath);
        expect(invalidRouteSpan, JSON.stringify(invalidRouteSpan)).toMatchObject({
            ended: true,
            started: true,
        });
        expect(invalidRouteSpan.elapsedMs, JSON.stringify(invalidRouteSpan)).not.toBeNull();

        const tabsAfterInvalid = await readWorkspaceTabState(session);
        expect(tabsAfterInvalid.tabIds, JSON.stringify(tabsAfterInvalid)).toContain(documentTabId);
        await activateWorkspaceTabById(session, documentTabId!);
        await waitForFitSettlement(session, DEEP_PAGE);
        const preserved = await readDocumentHostState(session, documentTabId);
        console.info(
            `[standard-pdf-invalid-open] ${JSON.stringify({
                beforeInvalid,
                invalidOpenOutcome,
                invalidRouteSpan,
                preserved,
                tabsAfterInvalid,
            })}`,
        );
        expect(preserved, JSON.stringify(preserved)).toMatchObject({
            committedPage: DEEP_PAGE,
            hostActive: true,
            mostVisiblePage: DEEP_PAGE,
            sidebarVisible: true,
            toolbarPage: DEEP_PAGE,
            totalPages: DEEP_PDF_PAGE_COUNT,
        });
    });

    it('keeps the right edge of a zoomed page at the native wheel limit', async () => {
        const { page } = sessionFixture.getSession();
        await page.setViewport({ width: 1440, height: 900, deviceScaleFactor: 2 });
        await openPdfInApp(page, await createMultiPageTextFixturePdf(`pan-to-edge-${Date.now()}.pdf`, 1), OPEN_TIMEOUT_MS);
        await clickVisibleToolbarButton(page, 'Fit Width');
        await clickVisibleToolbarButton(page, 'Zoom In');
        await waitForFunctionInPage(page, () => {
            const viewport = document.querySelector<HTMLElement>(
                '.editor-pane.is-active .workspace-host[data-workspace-active="true"] #pdf-viewer',
            );
            return viewport && viewport.scrollWidth > viewport.clientWidth + 20 && viewport.querySelector('[data-page-raster="current"]');
        });
        const read = () =>
            evaluateInPage(page, () => {
                const view = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active .workspace-host[data-workspace-active="true"] #pdf-viewer',
                )!;
                const bounds = view.getBoundingClientRect();
                const paper = view.querySelector('.page_container[data-page="1"]')!.getBoundingClientRect();
                const left = bounds.left + view.clientLeft;
                return {
                    x: left + view.clientWidth / 2,
                    y: bounds.top + view.clientHeight / 2,
                    offset: view.scrollLeft,
                    limit: view.scrollWidth - view.clientWidth,
                    leftMargin: paper.left - left,
                    rightMargin: left + view.clientWidth - paper.right,
                };
            });
        const start = await read();
        await page.mouse.move(start.x, start.y);
        await page.mouse.wheel({ deltaX: -start.limit * 2 });
        await waitForAnimationFrames(page, 5);
        const left = await read();
        await page.mouse.wheel({ deltaX: start.limit * 2 });
        await waitForAnimationFrames(page, 5);
        const right = await read();
        // The compositor can stay past the DOM position until a raster swap.
        // Both must have the same limit, even on classic-scrollbar systems.
        expect(left.offset).toBeLessThanOrEqual(1);
        expect(left.leftMargin).toBeGreaterThan(0);
        expect(Math.abs(right.offset - right.limit)).toBeLessThanOrEqual(1);
        expect(Math.abs(right.rightMargin - left.leftMargin)).toBeLessThanOrEqual(1);
    });
});
