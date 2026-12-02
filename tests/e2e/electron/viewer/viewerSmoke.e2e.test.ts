import {execFile} from 'node:child_process';
import {createHash} from 'node:crypto';
import {promisify} from 'node:util';
import {activateMenuItemAsUser, clickAsUser, clickFoundAsUser} from '@tests/e2e/electron/helpers/userInput';
import {describe, expect, it, onTestFinished} from 'vitest';
import {chmod, copyFile, cp, mkdir, readdir, readFile, rename, rm, stat, truncate, writeFile} from 'node:fs/promises';
import {decode as decodePng} from 'fast-png';
import {PDFDict, PDFDocument, PDFHexString, PDFName, PDFString, rgb, StandardFonts} from 'pdf-lib';
import {requireDocumentRef} from '@contracts/documentRef';
import {existsSync, mkdirSync} from 'node:fs';
import {basename, dirname, join, resolve} from 'node:path';
import {
    createAnnotatedLinkFixturePdf,
    createFixturePath,
    createLargeScannedFixturePdf,
    createMixedSizeTextFixturePdf,
    createNativeDjvuLatePageSearchFixture,
    createMultiPageTextFixturePdf,
    createNonEmbeddedCjkSearchFixturePdf,
    createOutlinePageLabelFixturePdf,
    createPngFixture,
    fixtureBookmark,
    NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY,
    readPdfAnnotationSummary,
    readPdfTextAnnotationRecords,
    resolveDjvuFixturePath,
    selectFixtureDescribe,
} from '@tests/e2e/electron/helpers/fixtures';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {buildSearchMarkerDjvu, MEASURED_SEARCH_MARKER_ORIENTATIONS} from '@tests/helpers/djvuSearchFixture';
import type {IElectronE2ESession} from '@tests/e2e/electron/helpers/startElectronE2ESession';
import type {IE2EWindow} from '@tests/e2e/electron/helpers/e2EWindow';
import {
    clickToolbarButtonWhenEnabled,
    clickVisibleToolbarButton,
    ensureSidebarOpen,
    goToPageViaToolbar,
    openDjvuInApp,
    openDocumentSidebarTab,
    openPdfInApp,
    scrollToPageWithWheel,
    waitForDjvuLoaded,
    waitForPdfLoaded,
    waitForToolbarCurrentPage,
    waitForViewerInteractive,
    triggerOpenPathInApp,
} from '@tests/e2e/electron/helpers/viewerCore';
import {activatePaneByTab, openNewPane, splitActiveTabFromTabMenu} from '@tests/e2e/electron/helpers/workspaceTabs';
import {countWarmHighlightPixels} from '@tests/e2e/electron/helpers/searchHighlightPaint';
import {describeToolbarPageIndicator, readToolbarPageIndicator} from '@tests/e2e/electron/helpers/toolbarPageIndicator';
import {
    isToolbarPageVisible,
    readViewportPageObservation,
    VISIBLE_PAGE_MIN_COVERAGE_RATIO,
    waitForViewportQuiet,
} from '@tests/e2e/electron/helpers/viewportPageObservation';
import {startTrustedWheelFling} from '@tests/e2e/electron/helpers/startTrustedWheelFling';
import {delay} from 'es-toolkit/promise';
import {readElectronWindowMetrics} from '@scripts/electron-run/resizeElectronWindow';
import {resolvePlatformArchTag} from '@electron/utils/platformArch';
import {waitForFunctionInPage} from '@tests/e2e/electron/helpers/pageRuntime';
import {enablePdfDiagnosticSession} from '@tests/e2e/electron/helpers/pdfDiagnosticSession';
import {
    callWorkspaceCommand,
    getWorkspaceToolbarSnapshot,
    requireWorkspaceCommand,
    waitForWorkspaceToolbarSnapshot,
} from '@tests/e2e/electron/helpers/workspaceExpose';
import {captureDocumentThumbnailParitySnapshot} from '@tests/e2e/electron/helpers/captureDocumentThumbnailParitySnapshot';
import {waitForAnimationFrames} from '@tests/e2e/electron/helpers/viewerVirtualizationContract';
import {getErrorMessage} from '@contracts/getErrorMessage';
import {expectWithinTimingBudget} from '@tests/e2e/electron/helpers/timingBudget';
import {getActiveWorkspaceWorkingCopyPath} from '@tests/e2e/electron/helpers/electronApiHelpers';
import {encodePdfSearchPagesPayload, SEARCH_INDEX_TEXT_BUDGET, type TSearchIndexInputLine} from '@contracts/searchIndexWire';
import {createPdfSearchWasmRunner, loadPdfSearchWasmModule} from '@electron/features/search/pdfSearchWasmRunner';
import {executePdfSearchWorkerCommand} from '@electron/features/search/pdfSearchWorkerOps';

async function writeControlledSearchIndex(
    indexPath: string,
    documentRevision: string,
    pageCount: number,
    pages: readonly TSearchIndexInputLine[],
) {
    const wasmModule = await loadPdfSearchWasmModule();
    const runner = createPdfSearchWasmRunner(wasmModule);
    try {
        return await executePdfSearchWorkerCommand(runner, {
            op: 'index',
            indexPath,
            documentRevision,
            pageCount,
            maxPageTextBytes: SEARCH_INDEX_TEXT_BUDGET.maxPageTextBytes,
            maxTotalTextBytes: SEARCH_INDEX_TEXT_BUDGET.maxTotalTextBytes,
            pagesBuffer: encodePdfSearchPagesPayload(pages),
        });
    } finally {
        runner.dispose();
    }
}
import {getWorkingCopyDerivedPath} from '@electron/file-access/documentStore';
import {createCanonicalTextBoxWithPointer} from '@tests/e2e/electron/helpers/viewerAnnotations';
import {setDjvuPageTextInFile} from '@tests/e2e/electron/helpers/djvuFixtureWriter';

interface IViewerSmokeSnapshot {
    hostHeight: number;
    viewerHeight: number;
    scrollTop: number;
    scrollHeight: number;
    clientHeight: number;
    visiblePages: number[];
    firstPageWidth: number;
    firstPageHeight: number;
    firstPagePainted: boolean;
}

interface IViewerScrollAttempt {
    maxScrollTop: number;
    scrollTop: number;
}

interface IBalancedScrollRegionGeometry {
    clientWidth: number;
    gutter: string;
    horizontalOverflow: number;
    leftBand: number;
    overflowY: string;
    rightBand: number;
}

interface IDjvuWheelMetricSample {
    clientHeight: number;
    committedPage: number;
    currentPage: number | null;
    imageCount: number;
    mountedRange: string;
    observedPage: number;
    maxVisibleGapPx: number;
    pageNumbers: number[];
    scrollHeight: number;
    scrollTop: number;
    surfaceHeight: number;
    virtualSpacerCount: number;
    virtualSpacerHeight: number;
    visibleImageCount: number;
    visiblePageNumbers: number[];
    visiblePendingWithoutSkeletonCount: number;
    visibleShellCount: number;
    visibleSkeletonCount: number;
    visibleUnoccupiedCount: number;
    visibleUnloadedFraction: number;
    requestedPage: number;
}

interface IDjvuWheelMetricSummary {
    finalPage: number | null;
    maxVisiblePage: number;
    maxMountedPages: number;
    maxScrollHeightDelta: number;
    maxSurfaceHeightDelta: number;
    maxVisibleGapPx: number;
    maxVisibleUnloadedFraction: number;
    minVisibleImageCount: number;
    monotonicScrollViolations: number;
    rangeTransitions: number;
    sampleCount: number;
    visibleImageZeroFrames: number;
    virtualSpacerCount: number;
    virtualSpacerHeight: number;
}

interface IDjvuVisibleInterval {
    bottom: number;
    top: number;
}

interface IDjvuToolbarPageSnapshot {
    currentPage?: number | null;
}

interface IDjvuWheelMetricWindow {
    __evbTestApi?: {getActiveToolbarSnapshot?: () => IDjvuToolbarPageSnapshot | null};
}

async function readBalancedScrollRegionGeometry(
    session: IElectronE2ESession,
    containerSelector: string,
    contentSelector: string,
): Promise<IBalancedScrollRegionGeometry> {
    return session.page.evaluate(
        (selectors) => {
            const container = document.querySelector<HTMLElement>(selectors.container);
            const content = document.querySelector<HTMLElement>(selectors.content);
            if (!container || !content) {
                throw new Error(`Balanced scroll geometry was not found: ${selectors.container} -> ${selectors.content}`);
            }
            const containerRect = container.getBoundingClientRect();
            const contentRect = content.getBoundingClientRect();
            const style = getComputedStyle(container);
            return {
                clientWidth: container.clientWidth,
                gutter: style.scrollbarGutter,
                horizontalOverflow: Math.max(0, container.scrollWidth - container.clientWidth),
                leftBand: contentRect.left - containerRect.left,
                overflowY: style.overflowY,
                rightBand: containerRect.right - contentRect.right,
            };
        },
        {
            container: containerSelector,
            content: contentSelector,
        },
    );
}

function expectBalancedScrollRegion(geometry: IBalancedScrollRegionGeometry, detail: string) {
    expect(geometry.gutter, detail).toBe('stable both-edges');
    expect(geometry.clientWidth, detail).toBeGreaterThan(0);
    expect(geometry.horizontalOverflow, detail).toBeLessThanOrEqual(2);
    expect(Math.abs(geometry.leftBand - geometry.rightBand), detail).toBeLessThanOrEqual(1.5);
}

function expectDocumentScrollRegion(geometry: IBalancedScrollRegionGeometry, detail: string) {
    expect(geometry.gutter, detail).toBe('stable');
    expect(geometry.clientWidth, detail).toBeGreaterThan(0);
    expect(geometry.horizontalOverflow, detail).toBeLessThanOrEqual(2);
}

type TSplitResizeDocumentKind = 'pdf' | 'djvu';

interface ISplitResizeViewportAnchor {
    busy: boolean;
    pageHeight: number;
    pageNumber: number | null;
    pagePointRatio: number;
    paneWidth: number;
    readyVisiblePageCount: number;
    scrollTop: number;
    visiblePageCount: number;
}

interface IDjvuSplitResizeContinuityFrame {
    busy: boolean;
    readyVisiblePageCount: number;
    visiblePageCount: number;
}

interface IDjvuSplitResizeContinuityProbe {
    active: boolean;
    frames: IDjvuSplitResizeContinuityFrame[];
}

interface IDjvuSplitResizeContinuityWindow extends Window {
    __djvuSplitResizeContinuityProbe?: IDjvuSplitResizeContinuityProbe;
}

interface IDjvuSidebarLifecycleFrame {
    busy: boolean;
    currentPage: number | null;
    errorText: string;
    readyVisiblePageCount: number;
    runtimeErrorText: string;
    visiblePageCount: number;
}

interface IDjvuSidebarLifecycleProbe {
    active: boolean;
    frames: IDjvuSidebarLifecycleFrame[];
}

interface IDjvuSidebarLifecycleWindow extends Window {
    __djvuSidebarLifecycleProbe?: IDjvuSidebarLifecycleProbe;
}

interface IDocumentSidebarResizeGeometry {
    configuredSashWidth: number;
    sashBackground: string;
    sashRight: number;
    sashWidth: number;
    sidebarWidth: number;
    viewerLeft: number;
    wrapperRight: number;
}

interface IDjvuNativeSearchProgressEvent {
    processed: number;
    requestId: string;
    status?: 'running' | 'success' | 'canceled' | 'failed';
    total: number;
}

interface IDjvuNativeSearchProgressProbe {
    events: IDjvuNativeSearchProgressEvent[];
    unsubscribe: () => void;
}

interface IDjvuNativeSearchProgressWindow extends Window {
    __djvuNativeSearchProgressProbe?: IDjvuNativeSearchProgressProbe;
}

const execFileAsync = promisify(execFile);
const VIEWER_SMOKE_OPEN_TIMEOUT_MS = 45_000;
const DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS = 90_000;
const DJVU_VIDEO_LIKE_VIEWPORT = {
    deviceScaleFactor: 1,
    height: 949,
    width: 1459,
};
const DJVU_VIDEO_ZOOM = 0.29;
const DJVU_VIDEO_START_PAGE = 11;
const DJVU_WHEEL_DELTA_Y = 320;
const DJVU_PROJECTED_SCROLL_START_PAGE = 27;
const DJVU_PROJECTED_SCROLL_DELTA_Y = 32;
const DJVU_PROJECTED_SCROLL_INTERVAL_MS = 12;
const DJVU_PROJECTED_SCROLL_STEPS = 650;
const DJVU_PROJECTED_SCROLL_WARMUP_SAMPLES = 3;
const DJVU_HIGH_ZOOM_REGRESSION_ZOOM = 4.72;
const DJVU_HIGH_ZOOM_PRESSURE_DURATION_MS = 5_500;
const SPLIT_RESIZE_ANCHOR_TOLERANCE = 0.08;
const WINDOW_RESIZE_FIXTURE_PAGE_COUNT = 16;
const WINDOW_RESIZE_ANCHOR_PAGE = 8;
// A third off the width is enough to re-fit every page and to collapse the
// toolbar into its overflow tier, which is where L4 can break.
const WINDOW_RESIZE_NARROW_RATIO = 2 / 3;
// Essential reader controls. Each one is reachable directly or through the
// overflow menu at any supported window size.
const WINDOW_RESIZE_ESSENTIAL_CONTROLS = ['Toggle Sidebar', 'Save', 'Print', 'Undo', 'Redo'];

const SIDEBAR_SEARCH_RUN_BUTTON = '.editor-pane.is-active [data-testid="document-sidebar"] .search-run-button:not(:disabled)';

async function clickEnabledDialogButton(page: IElectronE2ESession['page'], label: string) {
    // The dialog re-renders while its native conversion controls settle, so
    // the button is found again in the same page task that measures it.
    await clickFoundAsUser(
        page,
        (text: string) =>
            Array.from(document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')).find(
                (candidate) => candidate.textContent?.trim() === text && !candidate.disabled,
            ),
        label,
        {
            description: `dialog button ${label}`,
            timeoutMs: 30_000,
        },
    );
}

async function clickActiveTabCloseWithPointer(session: IElectronE2ESession) {
    await session.page.waitForFunction(
        () => {
            const button = document.querySelector<HTMLButtonElement>('.tab-list .tab.is-active .tab-close[aria-label="Close Tab"]');
            if (!button || button.disabled || button.getAttribute('aria-disabled') === 'true') {
                return false;
            }
            const rect = button.getBoundingClientRect();
            const style = window.getComputedStyle(button);
            return (
                rect.width > 8 &&
                rect.height > 8 &&
                style.display !== 'none' &&
                style.visibility !== 'hidden' &&
                Number(style.opacity || '1') > 0
            );
        },
        {timeout: 15_000},
    );

    const point = await session.page.evaluate(() => {
        const button = document.querySelector<HTMLButtonElement>('.tab-list .tab.is-active .tab-close[aria-label="Close Tab"]');
        if (!button) {
            return null;
        }
        const rect = button.getBoundingClientRect();
        const x = rect.left + rect.width / 2;
        const y = rect.top + rect.height / 2;
        const target = document.elementFromPoint(x, y);
        return {
            hitTarget: target === button || button.contains(target),
            x: Math.round(x),
            y: Math.round(y),
        };
    });
    expect(point).not.toBeNull();
    expect(point?.hitTarget).toBe(true);
    if (!point) {
        return;
    }

    await session.page.mouse.move(point.x, point.y);
    await session.page.mouse.down();
    await session.page.mouse.up();
}

interface ICloseTabState {
    activeTabTitle: string;
    bodyHasCrash: boolean;
    visibleWorkspaceFailure: boolean;
}

async function waitForCloseTabState(session: IElectronE2ESession): Promise<ICloseTabState> {
    const stateHandle = await session.page.waitForFunction(
        () => {
            const activeTabTitle = document.querySelector<HTMLElement>('.tab-list .tab.is-active')?.textContent?.trim() ?? '';
            const activeWorkspace = document.querySelector<HTMLElement>(
                '.editor-pane.is-active .workspace-host[data-workspace-active="true"]',
            );
            const visibleWorkspaceFailure = Array.from(
                activeWorkspace?.querySelectorAll<HTMLElement>('.workspace-host__loading[role="alert"]') ?? [],
            ).some((element) => globalThis.__evbE2E.isElementVisible(element));
            const bodyHasCrash = /RangeError|requirePageNumber|pageCount.?0|Internal Server Error/iu.test(document.body.innerText);
            if (!activeTabTitle.includes('New Tab') && !visibleWorkspaceFailure && !bodyHasCrash) {
                return false;
            }
            return {
                activeTabTitle,
                bodyHasCrash,
                visibleWorkspaceFailure,
            };
        },
        {timeout: 15_000},
    );
    const state = (await stateHandle.jsonValue()) as ICloseTabState;
    await stateHandle.dispose();
    return state;
}

interface IThumbnailPaintSample {
    containerClientHeight: number;
    containerScrollHeight: number;
    containerScrollTop: number;
    contentPixels: number;
    height: number;
    intersectsViewport: boolean;
    itemViewportTop: number;
    page: number;
    rendered: boolean;
    timeMs: number;
    width: number;
}

interface IThumbnailPaintProbe {
    samples: IThumbnailPaintSample[];
    stop: () => void;
}

interface IThumbnailPaintProbeWindow extends Window {
    __getPdfRasterProfileForE2E?: () => {maxBufferCanvasPixels: number};
    __getWorkspaceSurfaceBudgetForE2E?: () => {
        effectiveMaxBytes: number;
        pressureLevel: string;
        reservedBytes: number;
    };
    __setWorkspaceSurfacePressureForE2E?: (level: 'none' | 'critical') => void;
    __thumbnailPaintProbe?: IThumbnailPaintProbe;
}

interface IMacWheelVisualProbe {
    samples: Array<{
        hasVisual: boolean;
        timeMs: number;
        visiblePageCount: number;
    }>;
    stop: () => void;
}

interface IMacWheelE2EWindow extends Window {
    __macWheelHeartbeat?: {
        lastAt: number;
        maxGapMs: number;
        sampleCount: number;
    };
    __macWheelHeartbeatTimer?: number;
    __macWheelModifierSamples?: Array<{
        ctrlKey: boolean;
        defaultPrevented: boolean;
        metaKey: boolean;
    }>;
    __macWheelVisualProbe?: IMacWheelVisualProbe;
}

const djvuFixture = resolveDjvuFixturePath();
const runDjvuSmokeOrSkip = selectFixtureDescribe(describe, djvuFixture);

async function copyDjvuFixtureForMutation(source: typeof djvuFixture, slug: string) {
    if (!source.path) {
        return source;
    }
    const copyPath = resolve(process.cwd(), '.devkit', 'tmp', `djvu-${slug}-source-${Date.now()}.djvu`);
    mkdirSync(dirname(copyPath), {recursive: true});
    await copyFile(source.path, copyPath);
    return {
        ...source,
        path: copyPath,
        reason: `Using copied DjVu fixture: ${copyPath}`,
    };
}

function readSplitResizeViewportAnchorFromPage(paneId: string, documentKind: TSplitResizeDocumentKind): ISplitResizeViewportAnchor {
    const pane =
        Array.from(document.querySelectorAll<HTMLElement>('.editor-pane')).find((candidate) => candidate.dataset.editorPaneId === paneId) ??
        null;
    const host = pane?.querySelector<HTMLElement>('.workspace-host') ?? null;
    const sourceSurface = host?.querySelector<HTMLElement>('[data-testid="document-page-source-viewer"]') ?? null;
    const viewport =
        documentKind === 'pdf'
            ? (host?.querySelector<HTMLElement>('#pdf-viewer') ?? null)
            : (sourceSurface?.closest<HTMLElement>('[data-document-viewer-chassis-viewport]') ?? null);
    const pageSelector =
        documentKind === 'pdf' ? '.page_container[data-page]' : '[data-testid="document-page-source-page"][data-page-number]';
    const pageElements = Array.from(viewport?.querySelectorAll<HTMLElement>(pageSelector) ?? []);
    const viewportRect = viewport?.getBoundingClientRect() ?? null;
    const viewportPointY = viewportRect ? viewportRect.top + viewportRect.height / 2 : 0;
    const visiblePages = viewportRect
        ? pageElements.filter((page) => {
              const rect = page.getBoundingClientRect();
              return Math.min(rect.bottom, viewportRect.bottom) - Math.max(rect.top, viewportRect.top) > 8;
          })
        : [];
    const anchorPage =
        visiblePages.find((page) => {
            const rect = page.getBoundingClientRect();
            return rect.top <= viewportPointY && rect.bottom >= viewportPointY;
        }) ??
        visiblePages.reduce<HTMLElement | null>((best, page) => {
            if (!viewportRect) {
                return best;
            }
            const visibleHeight = (candidate: HTMLElement) => {
                const rect = candidate.getBoundingClientRect();
                return Math.max(0, Math.min(rect.bottom, viewportRect.bottom) - Math.max(rect.top, viewportRect.top));
            };
            return !best || visibleHeight(page) > visibleHeight(best) ? page : best;
        }, null);
    const anchorRect = anchorPage?.getBoundingClientRect() ?? null;
    const readyVisiblePageCount = visiblePages.filter((page) => {
        if (documentKind === 'pdf') {
            const canvas = page.querySelector<HTMLCanvasElement>('.page_canvas canvas, canvas');
            return Boolean(canvas && canvas.width > 0 && canvas.height > 0);
        }
        const image = page.querySelector<HTMLImageElement>('[data-testid="document-page-source-image"]');
        return Boolean(image?.complete && image.naturalWidth > 0 && image.naturalHeight > 0);
    }).length;
    const banner = host?.querySelector<HTMLElement>('.djvu-banner') ?? null;

    return {
        busy: Boolean(
            host?.querySelector('.workspace-host__loading') ||
            banner?.getAttribute('aria-busy') === 'true' ||
            banner?.textContent?.includes('Opening DjVu'),
        ),
        pageHeight: Math.round(anchorRect?.height ?? 0),
        pageNumber: anchorPage
            ? Number.parseInt(documentKind === 'pdf' ? (anchorPage.dataset.page ?? '') : (anchorPage.dataset.pageNumber ?? ''), 10) || null
            : null,
        pagePointRatio: anchorRect && anchorRect.height > 0 ? (viewportPointY - anchorRect.top) / anchorRect.height : 0,
        paneWidth: Math.round(pane?.getBoundingClientRect().width ?? 0),
        readyVisiblePageCount,
        scrollTop: Math.round(viewport?.scrollTop ?? 0),
        visiblePageCount: visiblePages.length,
    };
}

async function readSplitResizeViewportAnchor(session: IElectronE2ESession, paneId: string, documentKind: TSplitResizeDocumentKind) {
    return session.page.evaluate(readSplitResizeViewportAnchorFromPage, paneId, documentKind);
}

async function waitForSplitResizeViewportAnchor(
    session: IElectronE2ESession,
    paneId: string,
    documentKind: TSplitResizeDocumentKind,
    expected: ISplitResizeViewportAnchor,
) {
    const deadline = Date.now() + 5_000;
    let snapshot = await readSplitResizeViewportAnchor(session, paneId, documentKind);
    while (
        Date.now() < deadline &&
        (snapshot.pageNumber !== expected.pageNumber ||
            Math.abs(snapshot.pagePointRatio - expected.pagePointRatio) > SPLIT_RESIZE_ANCHOR_TOLERANCE ||
            snapshot.readyVisiblePageCount === 0)
    ) {
        await session.page.evaluate(async () => {
            await new Promise((resolve) => setTimeout(resolve, 50));
        });
        snapshot = await readSplitResizeViewportAnchor(session, paneId, documentKind);
    }
    return snapshot;
}

async function splitActivePaneWithEmptyEditor(session: IElectronE2ESession) {
    const sourcePaneId = await session.page.$eval('.editor-pane.is-active', (pane) => (pane as HTMLElement).dataset.editorPaneId ?? null);
    expect(sourcePaneId).not.toBeNull();
    await openNewPane(session.page, 'right');
    return sourcePaneId!;
}

async function nudgeActiveDocumentViewportWithWheel(session: IElectronE2ESession, documentKind: TSplitResizeDocumentKind, deltaY: number) {
    const point = await session.page.evaluate((kind: TSplitResizeDocumentKind) => {
        const host = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
        const surface = host?.querySelector<HTMLElement>('[data-testid="document-page-source-viewer"]') ?? null;
        const viewport =
            kind === 'pdf'
                ? (host?.querySelector<HTMLElement>('#pdf-viewer') ?? null)
                : (surface?.closest<HTMLElement>('[data-document-viewer-chassis-viewport]') ?? null);
        if (!viewport) {
            return null;
        }
        const rect = viewport.getBoundingClientRect();
        return {
            x: Math.round(rect.left + rect.width / 2),
            y: Math.round(rect.top + rect.height / 2),
        };
    }, documentKind);
    if (!point) {
        throw new Error(`Active ${documentKind} viewport was not found`);
    }
    await session.page.mouse.move(point.x, point.y);
    await session.page.mouse.wheel({deltaY});
    await session.page.evaluate(async () => {
        await new Promise<void>((resolve) => {
            requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
        });
    });
}

async function dragEditorDividerToRatio(session: IElectronE2ESession, targetRatio: number) {
    const geometry = await session.page.evaluate((ratio: number) => {
        const split =
            Array.from(document.querySelectorAll<HTMLElement>('.editor-split.is-horizontal')).find((candidate) => {
                const rect = candidate.getBoundingClientRect();
                return rect.width > 400 && rect.height > 300;
            }) ?? null;
        const sash = split?.querySelector<HTMLElement>(':scope > .editor-sash.is-vertical-line') ?? null;
        if (!split || !sash) {
            return null;
        }
        const splitRect = split.getBoundingClientRect();
        const sashRect = sash.getBoundingClientRect();
        return {
            startX: sashRect.left + sashRect.width / 2,
            targetX: splitRect.left + splitRect.width * ratio,
            y: sashRect.top + sashRect.height / 2,
        };
    }, targetRatio);
    if (!geometry) {
        throw new Error('Visible horizontal editor divider was not found');
    }

    await session.page.mouse.move(geometry.startX, geometry.y);
    await session.page.mouse.down();
    const steps = 12;
    for (let index = 1; index <= steps; index += 1) {
        const progress = index / steps;
        await session.page.mouse.move(geometry.startX + (geometry.targetX - geometry.startX) * progress, geometry.y);
        await session.page.evaluate(async () => {
            await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
        });
    }
    await session.page.mouse.up();
    await session.page.evaluate(async () => {
        await new Promise<void>((resolve) => {
            requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
        });
    });
}

async function readDocumentSidebarResizeGeometry(session: IElectronE2ESession) {
    return session.page.evaluate((): IDocumentSidebarResizeGeometry | null => {
        const host = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
        const wrapper = host?.querySelector<HTMLElement>('.sidebar-wrapper') ?? null;
        const sidebar = wrapper?.querySelector<HTMLElement>('[data-testid="document-sidebar"]') ?? null;
        const sash = wrapper?.querySelector<HTMLElement>('.sidebar-resizer') ?? null;
        const viewer = host?.querySelector<HTMLElement>('.workspace-main__viewer') ?? null;
        if (!wrapper || !sidebar || !sash || !viewer) {
            return null;
        }
        const rootStyle = window.getComputedStyle(document.documentElement);
        const sashRect = sash.getBoundingClientRect();
        return {
            configuredSashWidth: Number.parseFloat(rootStyle.getPropertyValue('--app-editor-sash-width')) || 0,
            sashBackground: window.getComputedStyle(sash).backgroundColor,
            sashRight: sashRect.right,
            sashWidth: sashRect.width,
            sidebarWidth: sidebar.getBoundingClientRect().width,
            viewerLeft: viewer.getBoundingClientRect().left,
            wrapperRight: wrapper.getBoundingClientRect().right,
        };
    });
}

async function dragDocumentSidebarDividerBy(session: IElectronE2ESession, deltaX: number) {
    const before = await readDocumentSidebarResizeGeometry(session);
    if (!before) {
        throw new Error('Visible document sidebar divider was not found');
    }
    const point = await session.page.evaluate(() => {
        const sash = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host .sidebar-resizer');
        if (!sash) {
            return null;
        }
        const rect = sash.getBoundingClientRect();
        return {
            x: rect.left + rect.width / 2,
            y: rect.top + rect.height / 2,
        };
    });
    if (!point) {
        throw new Error('Visible document sidebar divider geometry was unavailable');
    }

    await session.page.mouse.move(point.x, point.y);
    await session.page.mouse.down();
    await session.page.mouse.move(point.x + deltaX, point.y, {steps: 8});
    await session.page.mouse.up();
    await session.page.evaluate(async () => {
        await new Promise<void>((resolve) => {
            requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
        });
    });
    const after = await readDocumentSidebarResizeGeometry(session);
    if (!after) {
        throw new Error('Document sidebar divider disappeared after resize');
    }
    return {
        after,
        before,
    };
}

async function installDjvuSplitResizeContinuityProbe(session: IElectronE2ESession, paneId: string) {
    return session.page.evaluate((sourcePaneId: string) => {
        const probeWindow = window as IDjvuSplitResizeContinuityWindow;
        const sourcePane =
            Array.from(document.querySelectorAll<HTMLElement>('.editor-pane')).find(
                (candidate) => candidate.dataset.editorPaneId === sourcePaneId,
            ) ?? null;
        const host = sourcePane?.querySelector<HTMLElement>('.workspace-host') ?? null;
        const surface = host?.querySelector<HTMLElement>('[data-testid="document-page-source-viewer"]') ?? null;
        const viewport = surface?.closest<HTMLElement>('[data-document-viewer-chassis-viewport]') ?? null;
        if (!host || !viewport) {
            return false;
        }
        const probe: IDjvuSplitResizeContinuityProbe = {
            active: true,
            frames: [],
        };
        const sample = () => {
            if (!probe.active) {
                return;
            }
            const viewportRect = viewport.getBoundingClientRect();
            const visiblePages = Array.from(viewport.querySelectorAll<HTMLElement>('[data-testid="document-page-source-page"]')).filter(
                (page) => {
                    const rect = page.getBoundingClientRect();
                    return Math.min(rect.bottom, viewportRect.bottom) - Math.max(rect.top, viewportRect.top) > 8;
                },
            );
            const banner = host.querySelector<HTMLElement>('.djvu-banner');
            probe.frames.push({
                busy: Boolean(
                    host.querySelector('.workspace-host__loading') ||
                    banner?.getAttribute('aria-busy') === 'true' ||
                    banner?.textContent?.includes('Opening DjVu'),
                ),
                readyVisiblePageCount: visiblePages.filter((page) => {
                    const image = page.querySelector<HTMLImageElement>('[data-testid="document-page-source-image"]');
                    return Boolean(image?.complete && image.naturalWidth > 0 && image.naturalHeight > 0);
                }).length,
                visiblePageCount: visiblePages.length,
            });
            requestAnimationFrame(sample);
        };
        probeWindow.__djvuSplitResizeContinuityProbe = probe;
        requestAnimationFrame(sample);
        return true;
    }, paneId);
}

async function stopDjvuSplitResizeContinuityProbe(session: IElectronE2ESession) {
    return session.page.evaluate(() => {
        const probe = (window as IDjvuSplitResizeContinuityWindow).__djvuSplitResizeContinuityProbe;
        if (!probe) {
            return [];
        }
        probe.active = false;
        return probe.frames;
    });
}

function expectSplitResizeAnchorPreserved(actual: ISplitResizeViewportAnchor, expected: ISplitResizeViewportAnchor) {
    const detail = JSON.stringify({
        actual,
        expected,
    });
    expect(actual.pageNumber, detail).toBe(expected.pageNumber);
    expect(Math.abs(actual.pagePointRatio - expected.pagePointRatio), detail).toBeLessThanOrEqual(SPLIT_RESIZE_ANCHOR_TOLERANCE);
    expect(actual.visiblePageCount, detail).toBeGreaterThan(0);
    expect(actual.readyVisiblePageCount, detail).toBeGreaterThan(0);
}

async function readViewerSmokeSnapshot(session: IElectronE2ESession) {
    return session.page.evaluate((): IViewerSmokeSnapshot => {
        const visibleHost =
            Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).find((candidate) => {
                const rect = candidate.getBoundingClientRect();
                const style = window.getComputedStyle(candidate);
                return (
                    style.display !== 'none' &&
                    style.visibility !== 'hidden' &&
                    Number(style.opacity || '1') > 0 &&
                    rect.width > 100 &&
                    rect.height > 100
                );
            }) ?? null;
        const viewerHost = visibleHost?.querySelector<HTMLElement>('.workspace-viewer-host') ?? null;
        const viewer = visibleHost?.querySelector<HTMLElement>('#pdf-viewer') ?? null;
        const viewerRect = viewer?.getBoundingClientRect() ?? null;
        const firstPage = viewer?.querySelector<HTMLElement>('.page_container[data-page="1"]') ?? null;
        const firstPageRect = firstPage?.getBoundingClientRect() ?? null;
        const firstPageCanvas = firstPage?.querySelector<HTMLCanvasElement>('.page_canvas canvas, canvas') ?? null;
        const visiblePages =
            viewer && viewerRect
                ? Array.from(viewer.querySelectorAll<HTMLElement>('.page_container'))
                      .filter((pageElement) => {
                          const rect = pageElement.getBoundingClientRect();
                          return Math.min(rect.bottom, viewerRect.bottom) - Math.max(rect.top, viewerRect.top) > 8;
                      })
                      .map((pageElement) => Number.parseInt(pageElement.dataset.page ?? '', 10))
                      .filter(Number.isFinite)
                : [];

        return {
            hostHeight: Math.round(viewerHost?.getBoundingClientRect().height ?? 0),
            viewerHeight: Math.round(viewerRect?.height ?? 0),
            scrollTop: Math.round(viewer?.scrollTop ?? 0),
            scrollHeight: Math.round(viewer?.scrollHeight ?? 0),
            clientHeight: Math.round(viewer?.clientHeight ?? 0),
            visiblePages,
            firstPageWidth: Math.round(firstPageRect?.width ?? 0),
            firstPageHeight: Math.round(firstPageRect?.height ?? 0),
            firstPagePainted: Boolean(firstPageCanvas && firstPageCanvas.width > 0 && firstPageCanvas.height > 0),
        };
    });
}

async function waitForViewerSmokeSnapshot(
    session: IElectronE2ESession,
    minimums: {
        viewerHeight: number;
        firstPageHeight: number;
    } = {
        viewerHeight: 300,
        firstPageHeight: 300,
    },
) {
    await waitForFunctionInPage(
        session.page,
        (expected: typeof minimums) => {
            const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host #pdf-viewer');
            const firstPage = viewer?.querySelector<HTMLElement>('.page_container[data-page="1"]') ?? null;
            if (!viewer || !firstPage) {
                return false;
            }

            const viewerRect = viewer.getBoundingClientRect();
            const firstPageRect = firstPage.getBoundingClientRect();
            const canvas = firstPage.querySelector<HTMLCanvasElement>('.page_canvas canvas, canvas');
            const visibleHeight = Math.min(firstPageRect.bottom, viewerRect.bottom) - Math.max(firstPageRect.top, viewerRect.top);
            return (
                viewerRect.height > expected.viewerHeight &&
                firstPageRect.height > expected.firstPageHeight &&
                visibleHeight > 8 &&
                Boolean(canvas && canvas.width > 0 && canvas.height > 0)
            );
        },
        {timeout: VIEWER_SMOKE_OPEN_TIMEOUT_MS},
        minimums,
    );

    return readViewerSmokeSnapshot(session);
}

async function scrollToBottomOfPageOne(session: IElectronE2ESession) {
    const attempt = await session.page.evaluate((): IViewerScrollAttempt => {
        const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host #pdf-viewer');
        const firstPage = viewer?.querySelector<HTMLElement>('.page_container[data-page="1"]');
        if (!viewer || !firstPage) {
            return {
                maxScrollTop: 0,
                scrollTop: 0,
            };
        }

        const maxScrollTop = Math.max(0, firstPage.offsetTop + firstPage.offsetHeight - viewer.clientHeight);
        viewer.scrollTop = maxScrollTop;
        viewer.dispatchEvent(new Event('scroll', {bubbles: true}));
        return {
            maxScrollTop: Math.round(maxScrollTop),
            scrollTop: Math.round(viewer.scrollTop),
        };
    });
    await waitForFunctionInPage(
        session.page,
        () => {
            const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host #pdf-viewer');
            return Boolean(viewer && viewer.scrollTop > 20);
        },
        {timeout: 5_000},
    );
    return attempt;
}

async function zoomInUntilScrollable(session: IElectronE2ESession, start: IViewerSmokeSnapshot) {
    let previous = start;
    for (let attempt = 0; attempt < 4; attempt += 1) {
        const toolbarBefore = await getWorkspaceToolbarSnapshot(session.page);
        await clickVisibleToolbarButton(session.page, 'Zoom In');
        await waitForWorkspaceToolbarSnapshot(
            session.page,
            {minEffectiveZoom: (toolbarBefore?.effectiveZoom ?? 0) + 0.005},
            {timeoutMs: 10_000},
        );
        await waitForFunctionInPage(
            session.page,
            (previousWidth: number) => {
                const pageElement = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active .workspace-host #pdf-viewer .page_container[data-page="1"]',
                );
                return Boolean(pageElement && pageElement.getBoundingClientRect().width > previousWidth + 5);
            },
            {timeout: 10_000},
            previous.firstPageWidth,
        );

        const next = await readViewerSmokeSnapshot(session);
        if (next.scrollHeight > next.clientHeight + 20) {
            return next;
        }
        previous = next;
    }

    return previous;
}

function readDjvuWheelMetricSampleFromPage(): IDjvuWheelMetricSample {
    const toolbarCurrentPage = (window as Window & IDjvuWheelMetricWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.currentPage;
    const visibleHost =
        Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).find((candidate) => {
            const rect = candidate.getBoundingClientRect();
            const style = window.getComputedStyle(candidate);
            return (
                Boolean(candidate.querySelector('[data-testid="document-page-source-viewer"]')) &&
                style.display !== 'none' &&
                style.visibility !== 'hidden' &&
                Number(style.opacity || '1') > 0 &&
                rect.width > 100 &&
                rect.height > 100
            );
        }) ?? null;
    const surface = visibleHost?.querySelector<HTMLElement>('[data-testid="document-page-source-viewer"]') ?? null;
    const viewer = surface?.closest<HTMLElement>('[data-document-viewer-chassis-viewport]') ?? null;
    const chassis = viewer?.closest<HTMLElement>('.document-viewer-chassis') ?? null;
    const viewerRect = viewer?.getBoundingClientRect() ?? null;
    // The opening-page shell is teleported beside the source surface while a
    // viewport transition commits. Count shells from the chassis viewport so
    // that temporary ownership move is not misreported as a missing page.
    const pageShells = Array.from(viewer?.querySelectorAll<HTMLElement>('[data-testid="document-page-source-page"]') ?? []);
    const virtualSpacers: HTMLElement[] = [];
    const pageNumbers = pageShells.map((pageElement) => Number.parseInt(pageElement.dataset.pageNumber ?? '', 10)).filter(Number.isFinite);
    let maxVisibleGapPx = 0;
    let totalVisibleShellArea = 0;
    let unloadedVisibleShellArea = 0;
    let visibleImageCount = 0;
    let visiblePendingWithoutSkeletonCount = 0;
    let visibleSkeletonCount = 0;
    let visibleUnoccupiedCount = 0;
    const visiblePageNumbers: number[] = [];
    const visibleIntervals: IDjvuVisibleInterval[] = [];

    if (viewer && viewerRect) {
        for (const pageElement of pageShells) {
            const rect = pageElement.getBoundingClientRect();
            const visibleTop = Math.max(rect.top, viewerRect.top);
            const visibleBottom = Math.min(rect.bottom, viewerRect.bottom);
            const visibleHeight = Math.max(0, visibleBottom - visibleTop);
            if (visibleHeight <= 8) {
                continue;
            }

            const pageNumber = Number.parseInt(pageElement.dataset.pageNumber ?? '', 10);
            if (Number.isFinite(pageNumber)) {
                visiblePageNumbers.push(pageNumber);
            }
            visibleIntervals.push({
                top: visibleTop,
                bottom: visibleBottom,
            });
            const visibleArea = visibleHeight * Math.max(1, Math.min(rect.width, viewerRect.width));
            totalVisibleShellArea += visibleArea;
            const hasImage = Boolean(pageElement.querySelector('img'));
            if (hasImage) {
                visibleImageCount += 1;
            } else {
                unloadedVisibleShellArea += visibleArea;
            }
            const hasDocumentSkeleton = Boolean(pageElement.querySelector('.document-source-viewer__skeleton .document-page-skeleton'));
            if (hasDocumentSkeleton) {
                visibleSkeletonCount += 1;
            }
            if (!hasImage && !hasDocumentSkeleton) {
                visibleUnoccupiedCount += 1;
            }
            if (pageElement.dataset.pageSourceVisual === 'skeleton' && !hasDocumentSkeleton) {
                visiblePendingWithoutSkeletonCount += 1;
            }
        }

        visibleIntervals.sort((left, right) => left.top - right.top);
        let cursor = viewerRect.top;
        for (const interval of visibleIntervals) {
            maxVisibleGapPx = Math.max(maxVisibleGapPx, Math.max(0, interval.top - cursor));
            cursor = Math.max(cursor, interval.bottom);
        }
        maxVisibleGapPx = Math.max(maxVisibleGapPx, Math.max(0, viewerRect.bottom - cursor));
    }

    return {
        clientHeight: Math.round(viewer?.clientHeight ?? 0),
        committedPage: Number(chassis?.dataset.viewportCommittedPage ?? 0),
        currentPage:
            typeof toolbarCurrentPage === 'number' && Number.isFinite(toolbarCurrentPage)
                ? Math.trunc(toolbarCurrentPage)
                : Number.parseInt(
                      visibleHost?.querySelector('.page-controls-current')?.textContent ??
                          document.querySelector('.page-controls-current')?.textContent ??
                          '',
                      10,
                  ) || null,
        imageCount: viewer?.querySelectorAll('[data-testid="document-page-source-image"]').length ?? 0,
        mountedRange: pageNumbers.length > 0 ? `${pageNumbers[0]}-${pageNumbers.at(-1)}` : 'empty',
        observedPage: Number(chassis?.dataset.viewportObservedPage ?? 0),
        maxVisibleGapPx: Math.round(maxVisibleGapPx),
        pageNumbers,
        scrollHeight: Math.round(viewer?.scrollHeight ?? 0),
        scrollTop: Math.round(viewer?.scrollTop ?? 0),
        surfaceHeight: Math.round(surface?.getBoundingClientRect().height ?? 0),
        virtualSpacerCount: virtualSpacers.length,
        virtualSpacerHeight: Math.round(virtualSpacers.reduce((total, spacer) => total + spacer.getBoundingClientRect().height, 0)),
        visibleImageCount,
        visiblePageNumbers,
        visiblePendingWithoutSkeletonCount,
        visibleShellCount: visiblePageNumbers.length,
        visibleSkeletonCount,
        visibleUnoccupiedCount,
        visibleUnloadedFraction: totalVisibleShellArea > 0 ? unloadedVisibleShellArea / totalVisibleShellArea : 1,
        requestedPage: Number(chassis?.dataset.viewportRequestedPage ?? 0),
    };
}

async function readDjvuWheelMetricSample(session: IElectronE2ESession) {
    return session.page.evaluate(readDjvuWheelMetricSampleFromPage);
}

function getMaxDelta(values: number[]) {
    if (values.length <= 1) {
        return 0;
    }

    let maxDelta = 0;
    for (let index = 1; index < values.length; index += 1) {
        maxDelta = Math.max(maxDelta, Math.abs(values[index]! - values[index - 1]!));
    }
    return maxDelta;
}

function summarizeDjvuWheelMetrics(samples: IDjvuWheelMetricSample[]): IDjvuWheelMetricSummary {
    let monotonicScrollViolations = 0;
    let rangeTransitions = 0;
    for (let index = 1; index < samples.length; index += 1) {
        if (samples[index]!.scrollTop + 2 < samples[index - 1]!.scrollTop) {
            monotonicScrollViolations += 1;
        }
        if (samples[index]!.mountedRange !== samples[index - 1]!.mountedRange) {
            rangeTransitions += 1;
        }
    }

    return {
        finalPage: samples.at(-1)?.currentPage ?? null,
        maxVisiblePage: Math.max(0, ...samples.flatMap((sample) => sample.visiblePageNumbers)),
        maxMountedPages: Math.max(0, ...samples.map((sample) => sample.pageNumbers.length)),
        maxScrollHeightDelta: getMaxDelta(samples.map((sample) => sample.scrollHeight)),
        maxSurfaceHeightDelta: getMaxDelta(samples.map((sample) => sample.surfaceHeight)),
        maxVisibleGapPx: Math.max(0, ...samples.map((sample) => sample.maxVisibleGapPx)),
        maxVisibleUnloadedFraction: Math.max(0, ...samples.map((sample) => sample.visibleUnloadedFraction)),
        minVisibleImageCount: Math.min(Number.MAX_SAFE_INTEGER, ...samples.map((sample) => sample.visibleImageCount)),
        monotonicScrollViolations,
        rangeTransitions,
        sampleCount: samples.length,
        visibleImageZeroFrames: samples.filter((sample) => sample.visibleImageCount === 0).length,
        virtualSpacerCount: Math.max(0, ...samples.map((sample) => sample.virtualSpacerCount)),
        virtualSpacerHeight: Math.max(0, ...samples.map((sample) => sample.virtualSpacerHeight)),
    };
}

async function configureDjvuWheelMetricStart(session: IElectronE2ESession, startPage = DJVU_VIDEO_START_PAGE) {
    await requireWorkspaceCommand(session.page, 'setCustomZoomFromDisplay', [DJVU_VIDEO_ZOOM]);
    await waitForWorkspaceToolbarSnapshot(
        session.page,
        {
            continuousScroll: true,
            minEffectiveZoom: DJVU_VIDEO_ZOOM - 0.005,
            minTotalPages: 100,
        },
        {timeoutMs: 10_000},
    );

    const toolbarSnapshot = await getWorkspaceToolbarSnapshot(session.page);
    expect(toolbarSnapshot?.effectiveZoom ?? 0).toBeCloseTo(DJVU_VIDEO_ZOOM, 1);

    await requireWorkspaceCommand(session.page, 'handleGoToPage', [startPage]);
    await waitForWorkspaceToolbarSnapshot(session.page, {currentPage: startPage}, {timeoutMs: 20_000});
    await waitForFunctionInPage(
        session.page,
        (pageNumber: number) => {
            const surface = document.querySelector<HTMLElement>('[data-testid="document-page-source-viewer"]');
            const viewer = surface?.closest<HTMLElement>('[data-document-viewer-chassis-viewport]');
            const startPage = surface?.querySelector<HTMLElement>(
                `[data-testid="document-page-source-page"][data-page-number="${pageNumber}"]`,
            );
            return Boolean(viewer && viewer.scrollTop > 0 && startPage && startPage.querySelector('img'));
        },
        {timeout: 20_000},
        startPage,
    );

    await session.page.evaluate(async () => {
        await new Promise((resolve) => setTimeout(resolve, 320));
    });
}

async function collectDjvuWheelMetricSamples(session: IElectronE2ESession) {
    const samples: IDjvuWheelMetricSample[] = [await readDjvuWheelMetricSample(session)];
    const viewerCenter = await session.page.evaluate(() => {
        const surface = document.querySelector<HTMLElement>('[data-testid="document-page-source-viewer"]');
        const viewer = surface?.closest<HTMLElement>('[data-document-viewer-chassis-viewport]');
        if (!viewer) {
            throw new Error('DjVu viewer container was not found');
        }
        const rect = viewer.getBoundingClientRect();
        return {
            x: Math.round(rect.left + rect.width / 2),
            y: Math.round(rect.top + rect.height / 2),
        };
    });
    await session.page.mouse.move(viewerCenter.x, viewerCenter.y);

    for (let index = 0; index < 120; index += 1) {
        await session.page.mouse.wheel({deltaY: DJVU_WHEEL_DELTA_Y});
        await session.page.evaluate(async () => {
            await new Promise((resolve) => setTimeout(resolve, 24));
        });
        const sample = await readDjvuWheelMetricSample(session);
        samples.push(sample);
        if ((sample.currentPage ?? 0) >= 30 && index >= 40) {
            break;
        }
    }

    return samples;
}

async function collectDjvuProjectedScrollMetricSamples(session: IElectronE2ESession) {
    const samples: IDjvuWheelMetricSample[] = [await readDjvuWheelMetricSample(session)];
    // A synthetic wheel event followed by the test moving scrollTop itself
    // proved nothing about the viewer's own scrolling: the test performed the
    // scroll. These are trusted wheel events over the viewer, so the viewer
    // decides where the window goes.
    const viewerCentre = await session.page.evaluate(() => {
        const surface = document.querySelector<HTMLElement>('[data-testid="document-page-source-viewer"]');
        const viewer = surface?.closest<HTMLElement>('[data-document-viewer-chassis-viewport]');
        if (!viewer) {
            throw new Error('DjVu viewer container was not found');
        }
        const rect = viewer.getBoundingClientRect();
        return {
            x: Math.round(rect.left + rect.width / 2),
            y: Math.round(rect.top + rect.height / 2),
        };
    });
    await session.page.mouse.move(viewerCentre.x, viewerCentre.y);

    for (let index = 0; index < DJVU_PROJECTED_SCROLL_STEPS; index += 1) {
        await session.page.mouse.wheel({deltaY: DJVU_PROJECTED_SCROLL_DELTA_Y});
        await session.page.evaluate(async (intervalMs: number) => {
            await new Promise((resolve) => setTimeout(resolve, intervalMs));
        }, DJVU_PROJECTED_SCROLL_INTERVAL_MS);
        samples.push(await readDjvuWheelMetricSample(session));
    }

    return samples;
}

/**
 * Everything a person can see about the reading position, the fit and the
 * chrome, read from the window: the rendered page rectangles, the scroll range
 * the viewport really has, the text line the reader was looking at, and which
 * toolbar controls a click could reach.
 */
async function readWindowLayoutObservation(
    session: IElectronE2ESession,
    anchor: {
        needle: string;
        page: number;
    },
) {
    return session.page.evaluate(
        (input: {essentialControls: string[]; needle: string; page: number}) => {
            const isHittable = (element: HTMLElement | null) => {
                if (!element?.isConnected) {
                    return false;
                }
                const style = window.getComputedStyle(element);
                if (style.display === 'none' || style.visibility === 'hidden' || Number(style.opacity || '1') === 0) {
                    return false;
                }
                const rect = element.getBoundingClientRect();
                if (rect.width <= 8 || rect.height <= 8) {
                    return false;
                }
                const hit = document.elementFromPoint(Math.round(rect.left + rect.width / 2), Math.round(rect.top + rect.height / 2));
                return Boolean(hit && (element.contains(hit) || hit.contains(element)));
            };
            // The toolbar keeps a zero-size copy of every control to measure their
            // natural widths, so a control counts as reachable only when one of
            // its copies is laid out and takes the click.
            const isControlReachable = (label: string) =>
                Array.from(document.querySelectorAll<HTMLElement>('button[aria-label]'))
                    .filter((candidate) => {
                        const ariaLabel = candidate.getAttribute('aria-label')?.trim() ?? '';
                        return ariaLabel === label || ariaLabel.startsWith(`${label} (`);
                    })
                    .some(isHittable);
            const host =
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]') ??
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const viewport = host?.querySelector<HTMLElement>('[data-document-viewer-chassis-viewport], #pdf-viewer') ?? null;
            if (!viewport) {
                throw new Error('The active document viewport was not found');
            }
            const viewportRect = viewport.getBoundingClientRect();
            const anchorPage = viewport.querySelector<HTMLElement>(`.page_container[data-page="${String(input.page)}"]`);
            const anchorPageRect = anchorPage?.getBoundingClientRect() ?? null;
            const anchorLine =
                Array.from(anchorPage?.querySelectorAll<HTMLElement>('.text-layer span, .textLayer span') ?? []).find((span) =>
                    (span.textContent ?? '').includes(input.needle),
                ) ?? null;
            const anchorLineRect = anchorLine?.getBoundingClientRect() ?? null;
            const overflowReachable = isControlReachable('More tools') || isControlReachable('Menu');

            return {
                anchorLineText: anchorLine?.textContent?.trim() ?? null,
                // Where the anchor line sits in the viewport, as a fraction of the
                // viewport height. R3's weak form only needs it to stay on screen.
                anchorLineTopRatio:
                    anchorLineRect && viewportRect.height > 0 ? (anchorLineRect.top - viewportRect.top) / viewportRect.height : null,
                anchorLineVisible: Boolean(
                    anchorLineRect && anchorLineRect.bottom > viewportRect.top && anchorLineRect.top < viewportRect.bottom,
                ),
                anchorPageCoveredHeight: anchorPageRect
                    ? Math.min(anchorPageRect.bottom, viewportRect.bottom) - Math.max(anchorPageRect.top, viewportRect.top)
                    : 0,
                anchorPageHeight: anchorPageRect?.height ?? 0,
                anchorPageWidth: anchorPageRect?.width ?? 0,
                // How far the anchor page's centre sits right of the centre of
                // the viewport's client area.
                anchorPageCentreOffset: anchorPageRect
                    ? anchorPageRect.left + anchorPageRect.width / 2 - (viewportRect.left + viewport.clientLeft + viewport.clientWidth / 2)
                    : null,
                contentWidth: window.innerWidth,
                horizontalScrollRange: viewport.scrollWidth - viewport.clientWidth,
                overflowReachable,
                unreachableControls: input.essentialControls.filter((label) => !isControlReachable(label) && !overflowReachable),
                viewportHeight: viewportRect.height,
                viewportWidth: viewportRect.width,
            };
        },
        {
            essentialControls: WINDOW_RESIZE_ESSENTIAL_CONTROLS,
            needle: anchor.needle,
            page: anchor.page,
        },
    );
}

interface ISkeletonFlashProbe {
    frames: Array<{
        elapsedMs: number;
        rendered: boolean;
        skeletonVisible: boolean;
    }>;
    startedAt: number | null;
}

interface ISkeletonFlashProbeWindow extends Window {
    __skeletonFlashProbe?: ISkeletonFlashProbe;
}

describe('Electron E2E - Viewer Smoke', () => {
    const sessionFixture = createElectronE2ESessionFixture({sessionName: () => `e2e-viewer-smoke-${Date.now()}`});

    it('keeps the thumbnail rail in the middle after deleting a visible middle page', async () => {
        const session = sessionFixture.getSession();
        const {page} = session;
        await session.command('windowResize', [1280, 900]);
        const fixturePath = await createMultiPageTextFixturePdf(`thumbnail-delete-middle-${Date.now()}.pdf`, 144);
        onTestFinished(() => rm(fixturePath, {force: true}));
        await openPdfInApp(page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(page);
        await openDocumentSidebarTab(page, 'Pages');
        const railSelector = '.editor-pane.is-active [data-document-thumbnail-rail]';
        const middle = await page.$eval(railSelector, (element) => {
            const rect = element.getBoundingClientRect();
            return {
                x: rect.left + rect.width / 2,
                y: rect.top + rect.height / 2,
                top: Math.floor((element.scrollHeight - element.clientHeight) / 2),
            };
        });
        await page.mouse.move(middle.x, middle.y);
        await page.mouse.wheel({deltaY: middle.top});
        await waitForFunctionInPage(
            page,
            (target: number) => {
                const rail = document.querySelector<HTMLElement>('.editor-pane.is-active [data-document-thumbnail-rail]');
                return rail !== null && Math.abs(rail.scrollTop - target) < 2;
            },
            {timeout: 10_000},
            middle.top,
        );
        const firstFullyVisiblePage = () =>
            page.$eval(railSelector, (element) => {
                const bounds = element.getBoundingClientRect();
                const row = Array.from(element.querySelectorAll<HTMLElement>('[data-thumbnail-page]')).find((candidate) => {
                    const rect = candidate.getBoundingClientRect();
                    return rect.top >= bounds.top && rect.bottom <= bounds.bottom;
                });
                return row ? Number(row.dataset.thumbnailPage) : null;
            });
        await expect.poll(firstFullyVisiblePage).not.toBeNull();
        const before = (await firstFullyVisiblePage())!;
        expect(before).toBeGreaterThan(60);
        expect(before).toBeLessThan(85);
        await clickAsUser(page, `[data-thumbnail-page="${before}"] .pdf-thumbnail-selection-toggle`);
        await clickAsUser(page, 'button[aria-label="Delete Pages"]');
        await waitForFunctionInPage(
            page,
            () =>
                document.querySelector('.page-controls-display')?.textContent?.includes('143') ||
                Array.from(document.querySelectorAll('[role="dialog"] button')).some((button) => button.textContent?.trim() === 'Delete'),
            {timeout: 30_000},
        );
        if (await page.$('[role="dialog"]')) {
            await clickFoundAsUser(
                page,
                () =>
                    Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"] button')).find(
                        (button) => button.textContent?.trim() === 'Delete',
                    ),
                undefined,
                {description: 'confirm middle page deletion'},
            );
        }
        await waitForFunctionInPage(page, () => document.querySelector('.page-controls-display')?.textContent?.includes('143'), {
            timeout: 30_000,
        });
        await waitForViewerInteractive(page);
        await expect
            .poll(
                async () => {
                    const after = await firstFullyVisiblePage();
                    return after === null ? Number.POSITIVE_INFINITY : Math.abs(after - before);
                },
                {timeout: 10_000},
            )
            .toBeLessThanOrEqual(2);
    }, 90_000);

    it('shows only placeholders or sharp thumbnails and honors a click during a wheel tail', async () => {
        const {page} = sessionFixture.getSession();
        await page.setViewport({
            width: 1400,
            height: 900,
            deviceScaleFactor: 2,
        });
        const fixture =
            process.env.EVB_E2E_THUMBNAIL_STRESS_PDF ?? (await createLargeScannedFixturePdf(`thumbs-two-state-${Date.now()}.pdf`, 348, 0));
        await openPdfInApp(page, fixture, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(page);
        await openDocumentSidebarTab(page, 'Pages');
        const sash = await page.$('.editor-pane.is-active .sidebar-resizer');
        const sashBox = await sash!.boundingBox();
        await page.mouse.move(sashBox!.x + sashBox!.width / 2, sashBox!.y + 200);
        await page.mouse.down();
        await page.mouse.move(502, sashBox!.y + 200, {steps: 20});
        await page.mouse.up();
        await waitForFunctionInPage(page, () => Boolean(document.querySelector('.pdf-thumbnails canvas')), {timeout: 20_000});
        // Start in known nonblank pages, past the scan's blank front matter.
        await page.mouse.move(250, 450);
        await page.mouse.wheel({deltaY: 12_000});
        await waitForFunctionInPage(
            page,
            () => {
                const rail = document.querySelector<HTMLElement>('.pdf-thumbnails')!;
                const r = rail.getBoundingClientRect();
                return (
                    rail.scrollTop >= 11_900 &&
                    [...rail.querySelectorAll<HTMLCanvasElement>('canvas')].some((canvas) => {
                        const box = canvas.getBoundingClientRect();
                        return (
                            box.top < r.top + r.height / 2 &&
                            box.bottom > r.top + r.height / 2 &&
                            canvas.width >= box.width * devicePixelRatio
                        );
                    })
                );
            },
            {timeout: 30_000},
        );
        await page.evaluate(() => {
            const rail = document.querySelector<HTMLElement>('.pdf-thumbnails')!;
            const probe = {
                running: true,
                phase: 'forward',
                rows: [] as Array<{
                    page: number;
                    state: string;
                    width: number;
                    needed: number;
                    top: number;
                    height: number;
                    surface: number;
                    phase: string;
                }>,
                blankFrames: 0,
                downPage: 0,
                pressTop: 0,
                initialTop: rail.scrollTop,
                lastWheelAt: 0,
            };
            const surfaces = new Map<
                HTMLCanvasElement,
                {
                    id: number;
                    ink: boolean;
                }
            >();
            Object.assign(window, {__thumbsRegression: probe});
            rail.addEventListener(
                'wheel',
                (event) => {
                    probe.lastWheelAt = performance.timeOrigin + event.timeStamp;
                },
                {passive: true},
            );
            rail.addEventListener(
                'pointerdown',
                (event) => {
                    probe.downPage = Number((event.target as Element).closest<HTMLElement>('[data-thumbnail-page]')?.dataset.thumbnailPage);
                    probe.pressTop = rail.scrollTop;
                },
                {
                    capture: true,
                    once: true,
                },
            );
            const sample = () => {
                if (!probe.running) {
                    return;
                }
                const r = rail.getBoundingClientRect();
                const visible = [...rail.querySelectorAll<HTMLElement>('[data-thumbnail-page]')].filter((row) => {
                    const box = row.getBoundingClientRect();
                    return box.bottom > r.top && box.top < r.bottom;
                });
                const intervals = visible.map((row) => row.getBoundingClientRect()).sort((a, b) => a.top - b.top);
                let bottom = r.top;
                for (const interval of intervals) {
                    if (interval.top - bottom > 10) {
                        probe.blankFrames++;
                    }
                    bottom = Math.max(bottom, interval.bottom);
                }
                if (r.bottom - bottom > 10) {
                    probe.blankFrames++;
                }
                for (const row of visible) {
                    const canvas = row.querySelector('canvas');
                    const width = canvas?.width ?? 0;
                    const needed = (canvas?.getBoundingClientRect().width ?? 0) * devicePixelRatio;
                    if (canvas && width > 0 && !surfaces.has(canvas)) {
                        const pixels = canvas.getContext('2d')?.getImageData(0, 0, canvas.width, canvas.height).data;
                        const ink = pixels?.some((value, index) => index % 4 !== 3 && value < 230) ?? false;
                        surfaces.set(canvas, {
                            id: surfaces.size + 1,
                            ink,
                        });
                    }
                    const state = canvas
                        ? width === 0 || !surfaces.get(canvas)?.ink
                            ? 'blank'
                            : width + 1 < needed
                              ? 'low'
                              : 'final'
                        : row.querySelector('.document-thumbnail-list__placeholder')
                          ? 'placeholder'
                          : 'blank';
                    const bounds = row.getBoundingClientRect();
                    probe.rows.push({
                        page: Number(row.dataset.thumbnailPage),
                        state,
                        width,
                        needed,
                        top: bounds.top - r.top + rail.scrollTop,
                        height: bounds.height,
                        surface: canvas ? (surfaces.get(canvas)?.id ?? 0) : 0,
                        phase: probe.phase,
                    });
                }
                requestAnimationFrame(sample);
            };
            sample();
        });
        const box = await (await page.$('.pdf-thumbnails'))!.boundingBox();
        await page.mouse.move(box!.x + box!.width / 2, box!.y + box!.height / 2);
        for (let i = 0; i < 12; i++) {
            await page.mouse.wheel({deltaY: 650});
            await new Promise((resolve) => setTimeout(resolve, 40));
        }
        // A decaying tail keeps the same pages visible long enough to reveal a low-quality pass.
        for (let i = 0; i < 50; i++) {
            await page.mouse.wheel({deltaY: 3});
            await new Promise((resolve) => setTimeout(resolve, 45));
        }
        const returnDelta = await page.evaluate(() => {
            const probe = (
                window as Window & {
                    __thumbsRegression?: {
                        phase: string;
                        initialTop: number;
                    };
                }
            ).__thumbsRegression!;
            probe.phase = 'return';
            return probe.initialTop - document.querySelector<HTMLElement>('.pdf-thumbnails')!.scrollTop;
        });
        await page.mouse.wheel({deltaY: returnDelta});
        await waitForAnimationFrames(page, 4);
        // CDP makes each wheel packet a complete native sequence. Preserve the
        // tail's production time across renderer delays so CI load cannot turn
        // this one gesture into a new user intent at the shared idle boundary.
        const tailTimestamp = await page.evaluate(
            () => (window as Window & {__thumbsRegression?: {lastWheelAt: number}}).__thumbsRegression!.lastWheelAt / 1000,
        );
        const input = await page.createCDPSession();
        await page.mouse.down();
        await input.send('Input.dispatchMouseEvent', {
            type: 'mouseWheel',
            x: box!.x + box!.width / 2,
            y: box!.y + box!.height / 2,
            deltaX: 0,
            deltaY: -750,
            timestamp: tailTimestamp + 0.001,
        });
        await new Promise((resolve) => setTimeout(resolve, 80));
        await page.mouse.up();
        await input.send('Input.dispatchMouseEvent', {
            type: 'mouseWheel',
            x: box!.x + box!.width / 2,
            y: box!.y + box!.height / 2,
            deltaX: 0,
            deltaY: -50,
            timestamp: tailTimestamp + 0.002,
        });
        await input.detach();
        await new Promise((resolve) => setTimeout(resolve, 1_000));
        const observed = await page.evaluate(() => {
            const probe = (
                window as Window & {
                    __thumbsRegression?: {
                        running: boolean;
                        rows: Array<{
                            page: number;
                            state: string;
                            width: number;
                            needed: number;
                            top: number;
                            height: number;
                            surface: number;
                            phase: string;
                        }>;
                        blankFrames: number;
                        downPage: number;
                        pressTop: number;
                    };
                }
            ).__thumbsRegression!;
            probe.running = false;
            const current = Number(document.querySelector<HTMLElement>('.pdf-thumbnails .is-current')?.dataset.thumbnailPage);
            return {
                ...probe,
                current,
                afterTop: document.querySelector<HTMLElement>('.pdf-thumbnails')!.scrollTop,
            };
        });
        const indicator = await readToolbarPageIndicator(page);
        // After the old tail ends, a new gesture must scroll normally again.
        await page.mouse.wheel({deltaY: 400});
        await waitForFunctionInPage(
            page,
            (top: number) => document.querySelector<HTMLElement>('.pdf-thumbnails')!.scrollTop > top,
            {},
            observed.afterTop,
        );
        const initial = observed.rows.find((row) => row.phase === 'forward' && row.state === 'final' && row.page > 1)!;
        expect(initial, 'the initial cached page was painted before departure').toBeDefined();
        const returned = observed.rows.find((row) => row.phase === 'return' && row.page === initial?.page);
        expect.soft(returned, 'cached page returns with its existing sharp pixels').toMatchObject({
            state: 'final',
            surface: initial.surface,
        });
        const geometry = new Map<
            number,
            {
                top: number;
                height: number;
            }
        >();
        for (const row of observed.rows) {
            const before = geometry.get(row.page);
            if (before) {
                expect.soft(Math.abs(row.height - before.height), 'raster arrival does not resize a row').toBeLessThanOrEqual(1);
                expect.soft(Math.abs(row.top - before.top), 'raster arrival does not move a row').toBeLessThanOrEqual(1);
            } else {
                geometry.set(row.page, row);
            }
        }
        expect.soft(observed.afterTop, 'the pressed row stays under the pointer through the tail').toBe(observed.pressTop);
        await import('node:fs/promises').then((fs) =>
            fs.writeFile(
                resolve('.devkit/thumbs-e2e-observed.json'),
                JSON.stringify(
                    {
                        observed,
                        indicator,
                    },
                    null,
                    2,
                ),
            ),
        );
        expect.soft(observed.rows.length).toBeGreaterThan(0);
        expect
            .soft(
                observed.rows.filter((row) => row.state === 'low'),
                'no low-resolution stage',
            )
            .toEqual([]);
        expect
            .soft(
                observed.rows.filter((row) => row.state === 'blank'),
                'no empty thumbnail canvas',
            )
            .toEqual([]);
        expect.soft(observed.blankFrames, 'no empty rail').toBe(0);
        expect.soft(observed.downPage).toBeGreaterThan(0);
        expect.soft(observed.current, 'clicked row must become current within 1 s').toBe(observed.downPage);
        expect.soft(indicator.renderedPage, 'visible toolbar acknowledges clicked page').toBe(observed.downPage);
    }, 120_000);

    it('navigates when a pressed placeholder row receives its raster before release', async () => {
        const {page} = sessionFixture.getSession();
        await page.setViewport({
            width: 1400,
            height: 900,
            deviceScaleFactor: 2,
        });
        const fixture = await createLargeScannedFixturePdf(`thumbs-press-swap-${Date.now()}.pdf`, 348, 0);
        await openPdfInApp(page, fixture, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(page);
        await openDocumentSidebarTab(page, 'Pages');
        // Earlier cases leave other documents open with hidden rails; act only
        // on the rail the active pane shows.
        const readRail = () =>
            page.evaluate(() => {
                const rail = [...document.querySelectorAll<HTMLElement>('.editor-pane.is-active .pdf-thumbnails')].find(
                    (element) => element.getBoundingClientRect().width > 0,
                );
                const sash = [...document.querySelectorAll<HTMLElement>('.editor-pane.is-active .sidebar-resizer')].find(
                    (element) => element.getBoundingClientRect().height > 0,
                );
                const railBox = rail?.getBoundingClientRect();
                const sashBox = sash?.getBoundingClientRect();
                return railBox && sashBox
                    ? {
                          rail: {
                              x: railBox.x,
                              y: railBox.y,
                              width: railBox.width,
                          },
                          sash: {
                              x: sashBox.x + sashBox.width / 2,
                              y: sashBox.y + 200,
                          },
                      }
                    : null;
            });
        const before = await readRail();
        expect(before, 'the active pane shows its thumbnail rail').not.toBeNull();
        await page.mouse.move(before!.sash.x, before!.sash.y);
        await page.mouse.down();
        await page.mouse.move(502, before!.sash.y, {steps: 20});
        await page.mouse.up();
        const widened = await readRail();
        const point = {
            x: widened!.rail.x + widened!.rail.width / 2,
            y: widened!.rail.y + 200,
        };
        await page.mouse.move(point.x, point.y);
        await waitForFunctionInPage(
            page,
            ({x, y}: {x: number; y: number}) =>
                Boolean(document.elementFromPoint(x, y)?.closest('[data-thumbnail-page]')?.querySelector('canvas')),
            {timeout: 20_000},
            point,
        );
        await page.evaluate(({x, y}: {x: number; y: number}) => {
            const rail = document.elementFromPoint(x, y)!.closest<HTMLElement>('.pdf-thumbnails')!;
            const press = {
                downPage: 0,
                downHadRaster: true,
                upPage: 0,
                upHadRaster: false,
            };
            Object.assign(window, {__thumbsPressSwap: press});
            const rowOf = (event: Event) => (event.target as Element).closest<HTMLElement>('[data-thumbnail-page]');
            rail.addEventListener(
                'pointerdown',
                (event) => {
                    const row = rowOf(event);
                    press.downPage = Number(row?.dataset.thumbnailPage);
                    press.downHadRaster = Boolean(row?.querySelector('canvas'));
                },
                {
                    capture: true,
                    once: true,
                },
            );
            rail.addEventListener(
                'pointerup',
                (event) => {
                    const row = rowOf(event);
                    press.upPage = Number(row?.dataset.thumbnailPage);
                    press.upHadRaster = Boolean(row?.querySelector('canvas'));
                },
                {
                    capture: true,
                    once: true,
                },
            );
        }, point);
        // Rows render from pages the pdf.js worker prepares. Pausing that worker
        // keeps the rows a jump reveals as placeholders until the press is
        // down, and resuming it lands their rasters while it is held. An idle
        // worker stops only when the next request reaches it, so the press
        // waits for that stop. Every wait is bounded far inside the test
        // timeout, and one idempotent restore runs from finally and from
        // onTestFinished, so no path leaves the shared session's worker paused
        // or its button down.
        const worker = page.workers().find((candidate) => candidate.url().includes('pdf.worker'));
        expect(worker, 'the pdf.js worker serves this document').toBeDefined();
        const workerDebugger = worker!.client;
        let pressed = false;
        let restored = false;
        const bounded = (work: Promise<unknown>) =>
            Promise.race([work.catch(() => undefined), new Promise((resolve) => setTimeout(resolve, 5_000))]);
        const restore = async () => {
            if (restored) {
                return;
            }
            restored = true;
            if (pressed) {
                await bounded(page.mouse.up());
            }
            await bounded(workerDebugger.send('Debugger.resume'));
            await bounded(workerDebugger.send('Debugger.disable'));
        };
        onTestFinished(restore);
        await workerDebugger.send('Debugger.enable');
        const workerPaused = new Promise<true>((resolve) => workerDebugger.once('Debugger.paused', () => resolve(true)));
        await workerDebugger.send('Debugger.pause');
        try {
            await page.mouse.wheel({deltaY: 9_000});
            expect(await bounded(workerPaused), 'the pdf.js worker stops at a request').toBe(true);
            await waitForFunctionInPage(
                page,
                ({x, y}: {x: number; y: number}) =>
                    Boolean(
                        document
                            .elementFromPoint(x, y)
                            ?.closest('[data-thumbnail-page]')
                            ?.querySelector('.document-thumbnail-list__placeholder'),
                    ),
                {timeout: 10_000},
                point,
            );
            await page.mouse.down();
            pressed = true;
            await workerDebugger.send('Debugger.resume');
            // Hold the press until the row's raster replaces its placeholder.
            await waitForFunctionInPage(
                page,
                () => {
                    const press = (window as Window & {__thumbsPressSwap?: {downPage: number}}).__thumbsPressSwap!;
                    return Boolean(
                        document.querySelector(
                            `.editor-pane.is-active .pdf-thumbnails [data-thumbnail-page="${String(press.downPage)}"] canvas`,
                        ),
                    );
                },
                {timeout: 15_000},
            );
            pressed = false;
            await page.mouse.up();
        } finally {
            await restore();
        }
        const press = await page.evaluate(
            () =>
                (
                    window as Window & {
                        __thumbsPressSwap?: {
                            downPage: number;
                            downHadRaster: boolean;
                            upPage: number;
                            upHadRaster: boolean;
                        };
                    }
                ).__thumbsPressSwap!,
        );
        expect(press.downHadRaster, 'the press lands on a placeholder').toBe(false);
        expect(press.upHadRaster, 'the raster arrives before release').toBe(true);
        expect(press.upPage).toBe(press.downPage);
        const readCurrent = () =>
            Number(document.querySelector<HTMLElement>('.editor-pane.is-active .pdf-thumbnails .is-current')?.dataset.thumbnailPage);
        await waitForFunctionInPage(
            page,
            (expected: number) =>
                Number(document.querySelector<HTMLElement>('.editor-pane.is-active .pdf-thumbnails .is-current')?.dataset.thumbnailPage) ===
                expected,
            {timeout: 5_000},
            press.downPage,
        ).catch(() => undefined);
        expect(await page.evaluate(readCurrent), 'the pressed row becomes current').toBe(press.downPage);
        expect((await readToolbarPageIndicator(page)).renderedPage, 'the toolbar follows the pressed row').toBe(press.downPage);
    }, 120_000);

    it('selects a bookmark on the first activation and follows later page navigation', async () => {
        const {page} = sessionFixture.getSession();
        const fixture = await createOutlinePageLabelFixturePdf(`bookmark-selection-${Date.now()}.pdf`, [
            fixtureBookmark('Parent', 0, [fixtureBookmark('Child', 2), fixtureBookmark('Back reference', 0)]),
            fixtureBookmark('Appendix', 3),
            fixtureBookmark('Same page', 3),
        ]);
        // Only the macOS CI runner lands short of the first bookmark's page;
        // a failed wait reports the viewport timeline that moved it.
        await enablePdfDiagnosticSession(page, {render: true});
        await openPdfInApp(page, fixture, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(page);
        // Record every painted row layout from the moment the outline opens.
        // Rows that a reader can already click must not move afterwards: a
        // late passive expansion put "Child" under a click aimed at "Appendix".
        await page.evaluate(() => {
            const layouts: string[] = [];
            (window as Window & {__bookmarkRowLayouts?: string[]}).__bookmarkRowLayouts = layouts;
            const sample = () => {
                const layout = Array.from(document.querySelectorAll<HTMLElement>('.document-bookmark-item__row'))
                    .filter((row) => row.getBoundingClientRect().width > 0)
                    .map((row) => `${row.textContent?.trim() ?? ''}@${Math.round(row.getBoundingClientRect().top)}`)
                    .join('|');
                if (layout && layouts.at(-1) !== layout) {
                    layouts.push(layout);
                }
                if (layouts.length < 20) {
                    requestAnimationFrame(sample);
                }
            };
            requestAnimationFrame(sample);
        });
        await openDocumentSidebarTab(page, 'Bookmarks');
        await waitForFunctionInPage(page, () => document.querySelectorAll('.document-bookmark-item__row').length > 0, {timeout: 10_000});
        await waitForViewportQuiet(page);
        const rowLayouts = await page.evaluate(() => (window as Window & {__bookmarkRowLayouts?: string[]}).__bookmarkRowLayouts ?? []);
        expect(rowLayouts, JSON.stringify(rowLayouts)).toHaveLength(1);

        async function activate(title: string, key?: 'Enter' | 'Space') {
            // The outline loads after its tab opens; a user can only click a row it shows.
            await waitForFunctionInPage(
                page,
                (text: string) =>
                    Array.from(document.querySelectorAll<HTMLElement>('.document-bookmark-item__row, .pdf-bookmark-item-row')).some(
                        (row) => row.textContent?.trim() === text && row.getBoundingClientRect().width > 0,
                    ),
                {timeout: 10_000},
                title,
            );
            const rows = await page.$$('.document-bookmark-item__row, .pdf-bookmark-item-row');
            for (const row of rows) {
                const matches = await row.evaluate(
                    (element, text) => element.textContent?.trim() === text && element.getBoundingClientRect().width > 0,
                    title,
                );
                if (!matches) {
                    continue;
                }
                if (key) {
                    await row.focus();
                    await page.keyboard.press(key);
                } else {
                    await clickAsUser(page, row);
                }
                await page.mouse.move(700, 300);
                return;
            }
            throw new Error(`Bookmark row is not visible: ${title}`);
        }

        async function expectActive(title: string, pageNumber: number) {
            try {
                await waitForToolbarCurrentPage(page, pageNumber);
            } catch (error) {
                const timeline = await page.evaluate(() => {
                    const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active #pdf-viewer');
                    const trace =
                        (
                            window as Window & {
                                __getPdfRenderTrace?: () => Array<{
                                    event: string;
                                    payload?: unknown;
                                }>;
                            }
                        ).__getPdfRenderTrace?.() ?? [];
                    return {
                        viewer: viewer && {
                            scrollTop: viewer.scrollTop,
                            scrollHeight: viewer.scrollHeight,
                            clientWidth: viewer.clientWidth,
                            clientHeight: viewer.clientHeight,
                        },
                        trace: trace
                            .filter((entry) =>
                                /^(navigation-|resize-|workspace-|pdf-open-|document-open-|pdf-document-get-document)/.test(entry.event),
                            )
                            .slice(-160),
                    };
                });
                // Printed as well: a superseded CI run is cancelled before the
                // failure report, but streamed test output survives.
                console.log(`BOOKMARK_VIEWPORT_TIMELINE ${JSON.stringify(timeline)}`);
                throw new Error(`${error instanceof Error ? error.message : String(error)}\n${JSON.stringify(timeline)}`, {cause: error});
            }
            await waitForViewportQuiet(page);
            const observation = await page.evaluate((expectedPage) => {
                const active = Array.from(
                    document.querySelectorAll<HTMLElement>('.document-bookmark-item__row.is-active, .pdf-bookmark-item-row.is-active'),
                ).filter((row) => row.getBoundingClientRect().width > 0);
                const destination = document.querySelector<HTMLElement>(`.page_container[data-page="${expectedPage}"]`);
                const viewport = destination?.closest('#pdf-viewer')?.getBoundingClientRect();
                const text = destination?.querySelector<HTMLElement>('.textLayer span');
                const rect = text?.getBoundingClientRect();
                return {
                    titles: active.map((row) => row.textContent?.trim()),
                    borders: active.map((row) => getComputedStyle(row).borderTopColor),
                    destinationText: text?.textContent,
                    textVisible: Boolean(rect && viewport && rect.bottom > viewport.top && rect.top < viewport.bottom),
                };
            }, pageNumber);
            expect(observation.titles).toEqual([title]);
            expect(observation.borders).not.toContain('rgba(0, 0, 0, 0)');
            expect(observation.destinationText).toBe(`Metadata matrix page ${pageNumber}`);
            expect(observation.textVisible).toBe(true);
        }

        // Bookmark navigation is not a document open: the sidebar must stay
        // presented. A transient readiness drop used to report an open, which
        // closed the sidebar and re-anchored the viewer on another page.
        await page.evaluate(() => {
            const wrapper = document.querySelector<HTMLElement>('.editor-pane.is-active .sidebar-wrapper');
            const closings: string[] = [];
            (window as Window & {__bookmarkSidebarClosings?: string[]}).__bookmarkSidebarClosings = closings;
            if (!wrapper) {
                closings.push('missing sidebar wrapper');
                return;
            }
            new MutationObserver(() => {
                if (wrapper.classList.contains('is-closed')) {
                    closings.push(`closed at ${Math.round(performance.now())}`);
                }
            }).observe(wrapper, {
                attributes: true,
                attributeFilter: ['class'],
            });
        });
        await activate('Appendix');
        await expectActive('Appendix', 4);
        await activate('Same page');
        await expectActive('Same page', 4);
        await activate('Appendix', 'Enter');
        await expectActive('Appendix', 4);
        expect(
            await page.evaluate(
                () => (window as Window & {__bookmarkSidebarClosings?: string[]}).__bookmarkSidebarClosings ?? ['observer missing'],
            ),
        ).toEqual([]);
        await activate('Parent', 'Enter');
        await expectActive('Parent', 1);
        await activate('Child', 'Space');
        await expectActive('Child', 3);
        await openDocumentSidebarTab(page, 'Pages');
        await openDocumentSidebarTab(page, 'Bookmarks');
        await expectActive('Child', 3);
        await goToPageViaToolbar(page, 4);
        await expectActive('Same page', 4);
        await clickAsUser(page, '.document-bookmarks-toolbar__actions button');
        await activate('Parent');
        await expectActive('Parent', 1);
        await activate('Child', 'Enter');
        await expectActive('Child', 3);
        await clickAsUser(page, '.pdf-bookmark-item-row', {button: 'right'});
        await page.waitForSelector('.bookmarks-context-menu .pdf-context-menu__action', {visible: true});
        await clickAsUser(page, '.bookmarks-context-menu .pdf-context-menu__action');
        await page.waitForSelector('.pdf-bookmark-item-input', {visible: true});
        await page.keyboard.type('Two words');
        expect(await page.$eval('input.pdf-bookmark-item-input', (input) => input.value)).toBe('Two words');
        await page.keyboard.press('Escape');
        await goToPageViaToolbar(page, 2);
        await waitForToolbarCurrentPage(page, 2);
        await waitForViewportQuiet(page);
        // Reading the next page follows the preceding section, not outline order.
        expect(await page.$eval('.pdf-bookmark-item-row.is-active', (row) => row.textContent?.trim())).toBe('Parent');
        const toggle = await page.$('.pdf-bookmark-item-toggle');
        expect(toggle).not.toBeNull();
        await toggle!.focus();
        await page.keyboard.press('Enter');
        await waitForFunctionInPage(
            page,
            () => !Array.from(document.querySelectorAll('.document-bookmark-item__title')).some((title) => title.textContent === 'Child'),
        );
        await waitForToolbarCurrentPage(page, 2);
        await page.keyboard.press('Space');
        await waitForFunctionInPage(page, () =>
            Array.from(document.querySelectorAll('.document-bookmark-item__title')).some((title) => title.textContent === 'Child'),
        );
        await activate('Parent');
        await expectActive('Parent', 1);
    }, 90_000);

    it('lands on a bookmark destination activated while the sidebar is still opening', async () => {
        const {page} = sessionFixture.getSession();
        const fixture = await createOutlinePageLabelFixturePdf(`bookmark-sidebar-opening-${Date.now()}.pdf`, [
            fixtureBookmark('Parent', 0, [fixtureBookmark('Child', 2), fixtureBookmark('Back reference', 0)]),
            fixtureBookmark('Appendix', 3),
            fixtureBookmark('Same page', 3),
        ]);
        await openPdfInApp(page, fixture, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await waitForViewportQuiet(page);

        // R2: work that started before a deliberate navigation cannot move the
        // viewport afterwards. Opening the sidebar re-fits every page; a
        // bookmark clicked during that re-fit must still settle on its page.
        const observations: string[] = [];
        for (let attempt = 0; attempt < 3; attempt += 1) {
            await goToPageViaToolbar(page, 1);
            await waitForToolbarCurrentPage(page, 1);
            await waitForViewportQuiet(page);
            await clickToolbarButtonWhenEnabled(page, 'Toggle Sidebar');
            await waitForViewportQuiet(page);
            // Opens the sidebar and returns once its rows can take a click,
            // while the viewer is still re-fitting to the narrower pane.
            await ensureSidebarOpen(page);
            await page.waitForFunction(
                () =>
                    Array.from(document.querySelectorAll<HTMLElement>('.document-bookmark-item__row')).some(
                        (element) => element.textContent?.trim() === 'Appendix' && element.getBoundingClientRect().width > 0,
                    ),
                {
                    polling: 'mutation',
                    timeout: 10_000,
                },
            );
            const row = await page.$('::-p-xpath(//*[contains(@class, "document-bookmark-item__row")][normalize-space(.)="Appendix"])');
            expect(row).not.toBeNull();
            await clickAsUser(page, row!);
            await waitForToolbarCurrentPage(page, 4);
            await waitForViewportQuiet(page);
            observations.push(
                await page.evaluate(() => {
                    const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active #pdf-viewer');
                    const text = viewer?.querySelector<HTMLElement>('.page_container[data-page="4"] .textLayer span');
                    const viewport = viewer?.getBoundingClientRect();
                    const rect = text?.getBoundingClientRect();
                    return JSON.stringify({
                        text: text?.textContent ?? null,
                        visible: Boolean(rect && viewport && rect.bottom > viewport.top && rect.top < viewport.bottom),
                    });
                }),
            );
        }
        expect(observations).toEqual(
            Array.from({length: 3}, () =>
                JSON.stringify({
                    text: 'Metadata matrix page 4',
                    visible: true,
                }),
            ),
        );
    }, 120_000);

    it('closes and reopens an annotated PDF without crashing its workspace host', async () => {
        const session = sessionFixture.getSession();

        const fixturePath = await createAnnotatedLinkFixturePdf(`viewer-smoke-close-tab-${Date.now()}.pdf`);
        const annotationSummary = await readPdfAnnotationSummary(fixturePath);
        expect(annotationSummary.bySubtype.Link ?? 0).toBe(1);
        expect(annotationSummary.bySubtype.Text ?? 0).toBe(1);

        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await goToPageViaToolbar(session.page, 5);
        await waitForFunctionInPage(
            session.page,
            () => {
                const page = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active .workspace-host[data-workspace-active="true"] ' + '.page_container[data-page="5"]',
                );
                // Foreign links remain in PDF.js's read-only annotation layer. The
                // canonical EVB layer owns editable annotations, not link elements.
                return Boolean(
                    page?.querySelector(
                        '.annotation-layer .linkAnnotation a[data-href], ' + '.annotationLayer .linkAnnotation a[data-href]',
                    ),
                );
            },
            {timeout: VIEWER_SMOKE_OPEN_TIMEOUT_MS},
        );

        const rendererFailures: string[] = [];
        const isCloseCrash = (message: string) =>
            /RangeError|requirePageNumber|pageCount.?0|workspace-host|Document tab crashed|RENDERER_WORKSPACE_OPERATION_FAILED/iu.test(
                message,
            );
        const onConsole = (message: {type: () => string; text: () => string}) => {
            if (message.type() === 'error' && isCloseCrash(message.text())) {
                rendererFailures.push(`console:${message.text()}`);
            }
        };
        const onPageError = (error: unknown) => {
            const message = getErrorMessage(error);
            if (isCloseCrash(message)) {
                rendererFailures.push(`pageerror:${message}`);
            }
        };
        session.page.on('console', onConsole);
        session.page.on('pageerror', onPageError);

        try {
            await clickActiveTabCloseWithPointer(session);
            const closeState = await waitForCloseTabState(session);
            expect(closeState.activeTabTitle).toContain('New Tab');
            expect(closeState.bodyHasCrash).toBe(false);
            expect(closeState.visibleWorkspaceFailure).toBe(false);
            await session.page.waitForFunction(
                () =>
                    !document.querySelector('.app-toast-failure') &&
                    !document.body.innerText.match(/RangeError|requirePageNumber|pageCount.?0|Internal Server Error/iu),
                {timeout: 5_000},
            );
            expect(rendererFailures).toEqual([]);

            await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
            await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
            await goToPageViaToolbar(session.page, 5);
            await waitForFunctionInPage(
                session.page,
                () => {
                    const page = document.querySelector<HTMLElement>(
                        '.editor-pane.is-active .workspace-host[data-workspace-active="true"] ' + '.page_container[data-page="5"]',
                    );
                    return Boolean(
                        page?.querySelector(
                            '.annotation-layer .linkAnnotation a[data-href], ' + '.annotationLayer .linkAnnotation a[data-href]',
                        ),
                    );
                },
                {timeout: VIEWER_SMOKE_OPEN_TIMEOUT_MS},
            );
            expect(rendererFailures).toEqual([]);
        } finally {
            session.page.off('console', onConsole);
            session.page.off('pageerror', onPageError);
        }
    }, 120_000);

    it('loads Scan Cleanup through its skeleton, detection, and narrow overflow entry', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-scan-cleanup-workspace-${Date.now()}`,
        });

        await session.page.setViewport({
            deviceScaleFactor: 1,
            height: 900,
            width: 1_440,
        });
        const fixturePath = await createLargeScannedFixturePdf(`viewer-scan-cleanup-workspace-${Date.now()}.pdf`, 2, 0);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);

        await clickVisibleToolbarButton(session.page, 'Scan cleanup');
        await session.page.waitForSelector('.scan-cleanup-surface', {
            timeout: 10_000,
            visible: true,
        });

        expect(await session.page.$eval('[data-settings-tab="document"]', (tab) => tab.getAttribute('aria-checked'))).toBe('true');
        expect(await session.page.$('[role="combobox"][aria-label="Output mode"]')).toBeNull();
        await clickAsUser(session.page, '[data-settings-tab="pages"]');
        await session.page.waitForSelector('[role="combobox"][aria-label="Output mode"]', {visible: true});
        await clickAsUser(session.page, '[data-settings-tab="document"]');
        expect(await session.page.$('[role="combobox"][aria-label="Output mode"]')).toBeNull();
        const headerBottomEdges = await session.page.$$eval(
            '.scan-thumbnail-rail-header, .preview-header, .scan-cleanup-settings-header',
            (headers) => headers.map((header) => header.getBoundingClientRect().bottom),
        );
        expect(headerBottomEdges).toHaveLength(3);
        expect(Math.max(...headerBottomEdges) - Math.min(...headerBottomEdges)).toBeLessThanOrEqual(1);
        await waitForFunctionInPage(
            session.page,
            () => {
                const skeleton = document.querySelector<HTMLElement>('.preview-skeleton-page');
                const bounds = skeleton?.getBoundingClientRect();
                return Boolean(
                    skeleton &&
                    bounds &&
                    bounds.width > 0 &&
                    bounds.height > 0 &&
                    getComputedStyle(skeleton).display !== 'none' &&
                    !document.querySelector('.preview-result-layer'),
                );
            },
            {timeout: 10_000},
        );
        const initialPreviewState = await session.page.evaluate(() => {
            const skeleton = document.querySelector<HTMLElement>('.preview-skeleton-page');
            const bounds = skeleton?.getBoundingClientRect();
            return {
                caption: document.querySelector('.preview-viewport-caption')?.textContent ?? '',
                hasResult: document.querySelector('.preview-result-layer') !== null,
                skeletonHeight: bounds?.height ?? 0,
                skeletonWidth: bounds?.width ?? 0,
            };
        });
        expect(initialPreviewState.caption).toContain('Building cleanup preview');
        expect(initialPreviewState.hasResult).toBe(false);
        expect(initialPreviewState.skeletonWidth).toBeGreaterThan(0);
        expect(initialPreviewState.skeletonHeight).toBeGreaterThan(0);

        const readPreviewGeometry = (minimumMarginInsets?: {left: number; top: number; right: number; bottom: number}) => {
            const paper = document.querySelector<HTMLElement>('.preview-result-layer .uniform-canvas');
            const raster = paper?.querySelector<HTMLElement>('.placed-image');
            const content = paper?.querySelector<HTMLElement>('.content-overlay');
            const marginBoundary = paper?.querySelector<HTMLElement>('.margin-boundary-overlay');
            if (!paper || !raster || !content || !marginBoundary) {
                return null;
            }
            const paperBounds = paper.getBoundingClientRect();
            const rasterBounds = raster.getBoundingClientRect();
            const contentBounds = content.getBoundingClientRect();
            const marginBoundaryBounds = marginBoundary.getBoundingClientRect();
            const isVisible = (element: HTMLElement, bounds: DOMRect) => {
                const style = getComputedStyle(element);
                return style.display !== 'none' && style.visibility !== 'hidden' && bounds.width > 0 && bounds.height > 0;
            };
            if (
                !isVisible(paper, paperBounds) ||
                !isVisible(raster, rasterBounds) ||
                !isVisible(content, contentBounds) ||
                !isVisible(marginBoundary, marginBoundaryBounds)
            ) {
                return null;
            }
            const within = (inner: DOMRect, outer: DOMRect) =>
                inner.left >= outer.left - 1 &&
                inner.top >= outer.top - 1 &&
                inner.right <= outer.right + 1 &&
                inner.bottom <= outer.bottom + 1;
            const marginInsets = {
                left: paperBounds.width > 0 ? (marginBoundaryBounds.left - paperBounds.left) / paperBounds.width : 0,
                top: paperBounds.height > 0 ? (marginBoundaryBounds.top - paperBounds.top) / paperBounds.height : 0,
                right: paperBounds.width > 0 ? (paperBounds.right - marginBoundaryBounds.right) / paperBounds.width : 0,
                bottom: paperBounds.height > 0 ? (paperBounds.bottom - marginBoundaryBounds.bottom) / paperBounds.height : 0,
            };
            const contained =
                within(rasterBounds, paperBounds) && within(contentBounds, paperBounds) && within(marginBoundaryBounds, paperBounds);
            if (
                !contained ||
                (minimumMarginInsets !== undefined &&
                    (marginInsets.left <= minimumMarginInsets.left + 0.05 ||
                        marginInsets.top <= minimumMarginInsets.top + 0.05 ||
                        marginInsets.right <= minimumMarginInsets.right + 0.05 ||
                        marginInsets.bottom <= minimumMarginInsets.bottom + 0.05))
            ) {
                return null;
            }
            return {
                contained,
                marginInsets,
            };
        };
        const previewText = await session.page.evaluate(() => document.body.innerText);
        expect(previewText).not.toContain("Preview isn't available");
        expect(previewText).not.toContain('could not be cloned');
        expect(previewText).not.toContain('Could not be cloned');

        expect(await session.page.$eval('[data-margins-link]', (button) => button.getAttribute('aria-checked'))).toBe('true');
        expect(await session.page.$$eval('input[data-margin-side]', (inputs) => inputs.length)).toBe(1);

        const readAllMargins = () =>
            Array.from(document.querySelectorAll<HTMLInputElement>('input[data-margin-side]')).map((input) => Number(input.value));
        const marginsBefore = await session.page.evaluate(readAllMargins);
        await session.page.focus('input[data-margin-side="all"]');
        // A pixel can be visible while the previous preview frame is pinned.
        // Capture the first complete visible geometry in the same page task that
        // waits for it, so detection cannot expose a replacement gap to baseline.
        const baselineGeometryHandle = await waitForFunctionInPage(session.page, readPreviewGeometry, {timeout: 60_000});
        const baselineGeometry = (await baselineGeometryHandle.jsonValue()) as NonNullable<ReturnType<typeof readPreviewGeometry>>;
        await baselineGeometryHandle.dispose();
        expect(baselineGeometry).not.toBeNull();
        expect(baselineGeometry?.contained).toBe(true);
        const incrementCenter = await session.page.evaluate(() => {
            const input = document.querySelector<HTMLInputElement>('input[data-margin-side="all"]');
            let scope: HTMLElement | null = input;
            while (scope && !scope.querySelector('[data-slot="increment"] button')) {
                scope = scope.parentElement;
            }
            const button = scope?.querySelector<HTMLButtonElement>('[data-slot="increment"] button');
            if (!button) {
                return null;
            }
            const bounds = button.getBoundingClientRect();
            return {
                x: bounds.x + bounds.width / 2,
                y: bounds.y + bounds.height / 2,
            };
        });
        expect(incrementCenter).not.toBeNull();
        for (let click = 0; click < 3; click += 1) {
            await session.page.mouse.click(incrementCenter!.x, incrementCenter!.y);
        }
        const marginsAfterClicks = await session.page.evaluate(readAllMargins);
        expect(marginsAfterClicks).toEqual(marginsBefore.map((value) => value + 3));
        await clickAsUser(session.page, 'input[data-margin-side="all"]', {count: 3});
        await session.page.type('input[data-margin-side="all"]', '25');
        await session.page.keyboard.press('Enter');
        const sweptGeometryHandle = await waitForFunctionInPage(
            session.page,
            readPreviewGeometry,
            {timeout: 60_000},
            baselineGeometry.marginInsets,
        );
        const sweptGeometry = (await sweptGeometryHandle.jsonValue()) as NonNullable<ReturnType<typeof readPreviewGeometry>>;
        await sweptGeometryHandle.dispose();
        expect(sweptGeometry?.contained).toBe(true);

        // The settings scroll inside the rail; their gutters stay reserved so
        // a scrollbar appearing never shifts the controls sideways.
        const railGutter = await session.page.evaluate(() => {
            const scroller = document.querySelector<HTMLElement>('.scan-cleanup-settings-scroll');
            return scroller ? getComputedStyle(scroller).scrollbarGutter : null;
        });
        expect(railGutter).toBe('stable both-edges');
        await clickAsUser(session.page, '[data-margins-link][role="switch"]');
        await session.page.waitForSelector('input[data-margin-side="topMm"]', {visible: true});
        expect(await session.page.$eval('[data-margins-link]', (button) => button.getAttribute('aria-checked'))).toBe('false');
        expect(await session.page.$$eval('input[data-margin-side]', (inputs) => inputs.length)).toBe(4);

        const documentTopMargin = await session.page.$eval('input[data-margin-side="topMm"]', (input) =>
            Number((input as HTMLInputElement).value),
        );
        await clickAsUser(session.page, '[data-settings-tab="pages"]');
        await clickAsUser(session.page, 'input[data-margin-side="topMm"]', {count: 3});
        await session.page.type('input[data-margin-side="topMm"]', String(Math.max(0, documentTopMargin - 7)));
        await session.page.keyboard.press('Enter');
        await session.page.waitForSelector('[data-override-marker="margins"]', {visible: true});
        const marginResetLabel = await session.page.$eval('[data-reset-override="margins"]', (button) => button.getAttribute('aria-label'));
        expect(marginResetLabel).toBe('Reset to document');
        await clickAsUser(session.page, '[data-reset-override="margins"]');
        // The label can lose its marker before the controlled number field
        // renders the inherited value. Wait for the value the user sees too.
        await waitForFunctionInPage(
            session.page,
            (margin: number) => {
                const input = document.querySelector<HTMLInputElement>('input[data-margin-side="topMm"]');
                return !document.querySelector('[data-override-marker="margins"]') && input !== null && Number(input.value) === margin;
            },
            {},
            documentTopMargin,
        );
        const resetTopMargin = await session.page.$eval('input[data-margin-side="topMm"]', (input) =>
            Number((input as HTMLInputElement).value),
        );
        expect(resetTopMargin).toBe(documentTopMargin);
        expect(await session.page.$('[data-reset-override="margins"]')).toBeNull();

        await session.page.waitForSelector('.scan-thumbnail-rail .document-thumbnail-list__item', {
            timeout: 10_000,
            visible: true,
        });
        await waitForFunctionInPage(
            session.page,
            () => {
                const surface = document.querySelector<HTMLElement>('.scan-cleanup-surface');
                return (
                    surface?.dataset.detectionStatus === 'completed' &&
                    Array.from(document.querySelectorAll<HTMLElement>('.scan-thumbnail-overlay[data-classification]')).some(
                        (item) => item.dataset.classification !== 'unclassified',
                    )
                );
            },
            {timeout: 60_000},
        );
        const classifiedRows = await session.page.$$eval(
            '.scan-thumbnail-rail .document-thumbnail-list__item',
            (rows) =>
                rows.filter((row) => {
                    const classification = row.querySelector<HTMLElement>('.scan-thumbnail-overlay')?.dataset.classification;
                    const status = row.querySelector<HTMLElement>('.scan-thumbnail-status')?.textContent ?? '';
                    return classification !== undefined && classification !== 'unclassified' && status.trim() !== '';
                }).length,
        );
        expect(classifiedRows).toBeGreaterThan(0);

        const workspaceTitle = await session.page.$eval('.scan-cleanup-surface', (workspace) => workspace.getAttribute('aria-label') ?? '');
        expect(workspaceTitle).toContain('Scan cleanup');
        await session.page.keyboard.press('Escape');
        await session.page.waitForSelector('.scan-cleanup-surface', {
            timeout: 10_000,
            visible: true,
        });
        const thumbnailRows = await session.page.$$eval('.scan-thumbnail-rail .document-thumbnail-list__item', (rows) => rows.length);
        expect(thumbnailRows).toBeGreaterThan(0);

        await clickAsUser(session.page, '.scan-cleanup-toolbar-done');
        await session.page.waitForSelector('.scan-cleanup-surface', {
            hidden: true,
            timeout: 10_000,
        });

        await session.page.setViewport({
            deviceScaleFactor: 1,
            height: 900,
            width: 520,
        });
        await waitForFunctionInPage(
            session.page,
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('.editor-global-toolbar-shell[data-collapse-tier]')).some(
                    (toolbar) => toolbar.getBoundingClientRect().width > 0 && Number(toolbar.dataset.collapseTier ?? 0) >= 1,
                ),
            {timeout: 10_000},
        );
        await clickVisibleToolbarButton(session.page, 'More tools');
        await waitForFunctionInPage(
            session.page,
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).some((item) =>
                    (item.textContent ?? '').includes('Scan cleanup'),
                ),
            {timeout: 10_000},
        );
        expect(
            await session.page.evaluate(
                () =>
                    Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]'))
                        .find((candidate) => (candidate.textContent ?? '').includes('Scan cleanup'))
                        ?.querySelector('.overflow-menu-scan-cleanup-icon') != null,
            ),
            'the overflow entry shows the scissors icon',
        ).toBe(true);
        await clickFoundAsUser(
            session.page,
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find((candidate) =>
                    (candidate.textContent ?? '').includes('Scan cleanup'),
                ),
            null,
            {description: 'Scan cleanup overflow entry'},
        );
        await session.page.waitForSelector('.scan-cleanup-surface', {
            timeout: 10_000,
            visible: true,
        });

        const reentryState = await session.page.evaluate(() => ({hasResult: document.querySelector('.preview-result-layer') !== null}));
        expect(reentryState.hasResult).toBe(false);
        await waitForFunctionInPage(
            session.page,
            () => {
                const surface = document.querySelector<HTMLElement>('.scan-cleanup-surface');
                return (
                    surface?.dataset.detectionStatus === 'completed' &&
                    Array.from(document.querySelectorAll<HTMLElement>('.scan-thumbnail-overlay[data-classification]')).some(
                        (item) => item.dataset.classification !== 'unclassified',
                    )
                );
            },
            {timeout: 60_000},
        );
        const reentryClassifications = await session.page.$$eval('.scan-thumbnail-overlay[data-classification]', (overlays) =>
            overlays.map((overlay) => overlay.getAttribute('data-classification')),
        );
        expect(reentryClassifications.some((classification) => classification !== null && classification !== 'unclassified')).toBe(true);
        const narrowWorkspaceLayout = await session.page.evaluate(() => {
            const workspace = document.querySelector<HTMLElement>('.scan-cleanup-workspace');
            const thumbnails = document.querySelector<HTMLElement>('.scan-thumbnail-rail');
            const preview = document.querySelector<HTMLElement>('.preview-pane');
            const previewHeader = preview?.querySelector<HTMLElement>('.preview-header');
            const settings = document.querySelector<HTMLElement>('.scan-cleanup-options-rail');
            const controls = previewHeader ? Array.from(previewHeader.querySelectorAll<HTMLElement>('button, [role="radiogroup"]')) : [];
            const previewBounds = preview?.getBoundingClientRect();
            const headerBounds = previewHeader?.getBoundingClientRect();
            const settingsBounds = settings?.getBoundingClientRect();
            const thumbnailBounds = thumbnails?.getBoundingClientRect();
            const within = (inner: DOMRect, outer: DOMRect) =>
                inner.left >= outer.left - 1 &&
                inner.right <= outer.right + 1 &&
                inner.top >= outer.top - 1 &&
                inner.bottom <= outer.bottom + 1;
            return {
                controlsContained: Boolean(
                    headerBounds &&
                    controls.length > 0 &&
                    controls.every((control) => within(control.getBoundingClientRect(), headerBounds)),
                ),
                previewWidth: previewBounds?.width ?? 0,
                workspaceWidth: workspace?.clientWidth ?? 0,
                settingsBelowPreview: Boolean(previewBounds && settingsBounds && settingsBounds.top >= previewBounds.bottom - 1),
                thumbnailsVisible: Boolean(
                    thumbnails && thumbnailBounds && thumbnailBounds.width > 0 && getComputedStyle(thumbnails).display !== 'none',
                ),
            };
        });
        expect(narrowWorkspaceLayout).toMatchObject({
            controlsContained: true,
            settingsBelowPreview: true,
            thumbnailsVisible: true,
        });
        expect(narrowWorkspaceLayout.previewWidth).toBeGreaterThan(300);
    }, 150_000);

    it('renders bounded native cleanup detail tiles for zoomed and panned scan regions', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-scan-cleanup-detail-tile-${Date.now()}`,
        });

        await session.page.setViewport({
            deviceScaleFactor: 1,
            height: 900,
            width: 1_440,
        });
        const fixturePath = await createLargeScannedFixturePdf(`viewer-scan-cleanup-detail-tile-${Date.now()}.pdf`, 1, 0, 2);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);

        await clickVisibleToolbarButton(session.page, 'Scan cleanup');
        await session.page.waitForSelector('.scan-cleanup-surface', {
            timeout: 10_000,
            visible: true,
        });

        await clickAsUser(session.page, '[data-document-output]');
        await clickFoundAsUser(
            session.page,
            () => [...document.querySelectorAll('[role="option"]')].find((el) => el.textContent?.trim() === 'Color'),
            undefined,
            {description: 'Color output'},
        );
        await session.page.waitForSelector('.preview-result-layer img.cleaned-image.preview-pixel:not(.is-outgoing):not(.is-incoming)', {
            timeout: 60_000,
            visible: true,
        });

        await waitForFunctionInPage(
            session.page,
            () =>
                document.querySelectorAll('.preview-result-layer .output-fit-area').length === 1 &&
                document.querySelectorAll('.preview-result-layer .placed-image').length === 1,
            {timeout: 60_000},
        );

        await clickAsUser(session.page, '.preview-zoom-value');
        for (let step = 0; step < 3; step += 1) {
            await clickAsUser(session.page, 'button[aria-label="Zoom in"]');
        }
        await waitForFunctionInPage(
            session.page,
            () => {
                const surface = document.querySelector<HTMLElement>('.preview-surface');
                return Boolean(surface?.classList.contains('can-pan-preview') && Number(surface.dataset.previewZoomPercent ?? 0) >= 175);
            },
            {timeout: 10_000},
        );
        await waitForFunctionInPage(
            session.page,
            () => {
                const detail = document.querySelector<HTMLImageElement>('.preview-result-layer img.preview-detail-pixel');
                return Boolean(detail?.src.startsWith('blob:') && detail.complete && detail.naturalWidth > 0 && detail.naturalHeight > 0);
            },
            {timeout: 60_000},
        );

        const readDetailTile = () =>
            session.page.evaluate(() => {
                const detail = document.querySelector<HTMLImageElement>('.preview-result-layer img.preview-detail-pixel');
                const placedImage = detail?.closest<HTMLElement>('.placed-image');
                const base = placedImage?.querySelector<HTMLImageElement>(
                    'img.cleaned-image.preview-pixel:not(.is-outgoing):not(.is-incoming)',
                );
                const output = detail?.closest<HTMLElement>('.output-fit-area');
                if (!detail || !placedImage || !base || !output) {
                    throw new Error('Cleanup detail tile geometry was not found');
                }
                const detailRect = detail.getBoundingClientRect();
                const baseRect = base.getBoundingClientRect();
                const leftRatio = Number.parseFloat(detail.style.left) / 100;
                const topRatio = Number.parseFloat(detail.style.top) / 100;
                const widthRatio = Number.parseFloat(detail.style.width) / 100;
                const heightRatio = Number.parseFloat(detail.style.height) / 100;
                return {
                    baseNaturalHeight: base.naturalHeight,
                    baseNaturalWidth: base.naturalWidth,
                    contained:
                        detailRect.left >= baseRect.left - 1 &&
                        detailRect.top >= baseRect.top - 1 &&
                        detailRect.right <= baseRect.right + 1 &&
                        detailRect.bottom <= baseRect.bottom + 1,
                    heightRatio,
                    leftRatio,
                    naturalHeight: detail.naturalHeight,
                    naturalWidth: detail.naturalWidth,
                    outputCount: document.querySelectorAll('.preview-result-layer .output-fit-area').length,
                    outputHalf: output.dataset.outputHalf ?? null,
                    renderedHeightRatio: detailRect.height / baseRect.height,
                    renderedLeftRatio: (detailRect.left - baseRect.left) / baseRect.width,
                    renderedTopRatio: (detailRect.top - baseRect.top) / baseRect.height,
                    renderedWidthRatio: detailRect.width / baseRect.width,
                    sameBaseOutput: detail.parentElement === base.parentElement,
                    src: detail.src,
                    topRatio,
                    widthRatio,
                };
            });
        const initialTile = await readDetailTile();

        await clickAsUser(session.page, 'button[role="radio"][aria-label="Original"]');
        await session.page.waitForSelector('button[role="radio"][aria-label="Original"][aria-checked="true"]');
        const pan = await session.page.evaluate(() => {
            const surface = document.querySelector<HTMLElement>('.preview-surface');
            if (!surface) {
                throw new Error('Cleanup preview surface was not found');
            }
            const rect = surface.getBoundingClientRect();
            const interactiveSelector = [
                'button',
                'input',
                'select',
                'textarea',
                '.content-overlay',
                '.placement-control',
                '.cutter-control',
            ].join(',');
            for (const yFraction of [0.15, 0.5, 0.85]) {
                for (const xFraction of [0.15, 0.5, 0.85]) {
                    const x = rect.left + rect.width * xFraction;
                    const y = rect.top + rect.height * yFraction;
                    const target = document.elementFromPoint(x, y);
                    if (target instanceof Element && !target.closest(interactiveSelector)) {
                        const direction = xFraction <= 0.5 ? 1 : -1;
                        return {
                            endX: x + direction * Math.min(240, rect.width * 0.25),
                            endY: y,
                            startX: x,
                            startY: y,
                        };
                    }
                }
            }
            throw new Error('No non-interactive cleanup preview pan target was found');
        });
        await session.page.mouse.move(pan.startX, pan.startY);
        await session.page.mouse.down();
        await session.page.mouse.move(pan.endX, pan.endY, {steps: 8});
        await session.page.mouse.up();
        await clickAsUser(session.page, 'button[role="radio"][aria-label="Cleaned"]');
        await session.page.waitForSelector('button[role="radio"][aria-label="Cleaned"][aria-checked="true"]');
        await waitForFunctionInPage(
            session.page,
            (previousSrc: string) => {
                const detail = document.querySelector<HTMLImageElement>('.preview-result-layer img.preview-detail-pixel');
                return Boolean(
                    detail?.src.startsWith('blob:') &&
                    detail.src !== previousSrc &&
                    detail.complete &&
                    detail.naturalWidth > 0 &&
                    detail.naturalHeight > 0,
                );
            },
            {timeout: 60_000},
            initialTile.src,
        );
        const pannedTile = await readDetailTile();

        for (const tile of [initialTile, pannedTile]) {
            const geometryTolerance = 0.01;
            const tileAspect = tile.naturalWidth / tile.naturalHeight;
            const regionAspect = (tile.widthRatio * tile.baseNaturalWidth) / (tile.heightRatio * tile.baseNaturalHeight);
            expect(tile.src.startsWith('blob:')).toBe(true);
            expect(tile.outputCount).toBe(1);
            expect(tile.outputHalf).toBe('full');
            expect(tile.sameBaseOutput).toBe(true);
            expect(tile.contained).toBe(true);
            expect(tile.naturalWidth * tile.naturalHeight).toBeLessThanOrEqual(4_000_000);
            expect(tile.widthRatio < 0.99 || tile.heightRatio < 0.99).toBe(true);
            expect(tile.leftRatio).toBeGreaterThanOrEqual(0);
            expect(tile.topRatio).toBeGreaterThanOrEqual(0);
            expect(tile.leftRatio + tile.widthRatio).toBeLessThanOrEqual(1);
            expect(tile.topRatio + tile.heightRatio).toBeLessThanOrEqual(1);
            expect(Math.abs(tile.renderedLeftRatio - tile.leftRatio)).toBeLessThanOrEqual(geometryTolerance);
            expect(Math.abs(tile.renderedTopRatio - tile.topRatio)).toBeLessThanOrEqual(geometryTolerance);
            expect(Math.abs(tile.renderedWidthRatio - tile.widthRatio), JSON.stringify(tile)).toBeLessThanOrEqual(geometryTolerance);
            expect(Math.abs(tile.renderedHeightRatio - tile.heightRatio)).toBeLessThanOrEqual(geometryTolerance);
            expect(Math.abs(tileAspect - regionAspect) / regionAspect).toBeLessThanOrEqual(geometryTolerance);
        }
        expect(pannedTile.src).not.toBe(initialTile.src);
        expect(
            Math.abs(pannedTile.leftRatio - initialTile.leftRatio) + Math.abs(pannedTile.topRatio - initialTile.topRatio),
        ).toBeGreaterThan(0);
    }, 150_000);

    it('keeps crop and screenshot selection overlays attached to the visible scrolled viewport', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-region-selection-overlay-${Date.now()}`,
        });

        await session.command('windowResize', [1_440, 900]);
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-region-selection-overlay-${Date.now()}.pdf`, 12);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await goToPageViaToolbar(session.page, 10);
        await waitForToolbarCurrentPage(session.page, 10, VIEWER_SMOKE_OPEN_TIMEOUT_MS);

        for (const tool of [
            {
                label: 'Screenshot',
                overlaySelector: '.snip-overlay.is-active',
                selectionSelector: '.snip-selection',
            },
            {
                label: 'Crop Pages',
                overlaySelector: '.crop-overlay.is-active',
                selectionSelector: '.crop-selection',
            },
        ]) {
            await clickVisibleToolbarButton(session.page, tool.label);
            await session.page.waitForSelector(tool.overlaySelector, {timeout: 10_000});
            const drag = await session.page.evaluate((overlaySelector: string) => {
                const viewport = document.querySelector<HTMLElement>('.editor-pane.is-active #pdf-viewer');
                const visiblePage = Array.from(
                    document.querySelectorAll<HTMLElement>('.editor-pane.is-active .page_container[data-page]'),
                ).find((page) => {
                    const viewportRect = viewport?.getBoundingClientRect();
                    const pageRect = page.getBoundingClientRect();
                    return Boolean(
                        viewportRect && Math.min(viewportRect.bottom, pageRect.bottom) - Math.max(viewportRect.top, pageRect.top) > 100,
                    );
                });
                const pageRect = visiblePage?.getBoundingClientRect();
                if (!viewport || !pageRect) {
                    return null;
                }
                const start = {
                    x: pageRect.left + Math.min(80, pageRect.width * 0.2),
                    y: Math.max(pageRect.top, viewport.getBoundingClientRect().top) + 80,
                };
                const end = {
                    x: Math.min(pageRect.right - 20, start.x + 180),
                    y: Math.min(pageRect.bottom - 20, start.y + 140),
                };
                return {
                    end,
                    overlayOwnsStart: Boolean(document.elementFromPoint(start.x, start.y)?.closest(overlaySelector)),
                    start,
                };
            }, tool.overlaySelector);
            expect(drag, `${tool.label} drag geometry`).not.toBeNull();
            expect(drag?.overlayOwnsStart, `${tool.label} overlay must own the visible page pointer`).toBe(true);
            if (!drag) {
                continue;
            }

            await session.page.mouse.move(drag.start.x, drag.start.y);
            await session.page.mouse.down();
            await session.page.mouse.move(drag.end.x, drag.end.y, {steps: 6});
            const selectionRect = await session.page.$eval(tool.selectionSelector, (selection) => {
                const rect = selection.getBoundingClientRect();
                return {
                    height: rect.height,
                    width: rect.width,
                };
            });
            expect(selectionRect.width, `${tool.label} selection width`).toBeGreaterThan(100);
            expect(selectionRect.height, `${tool.label} selection height`).toBeGreaterThan(80);
            if (tool.label === 'Screenshot') {
                await session.page.mouse.up();
                await clickAsUser(session.page, '[data-capture-confirm]');
                await session.page.waitForSelector('.snip-flash', {timeout: 10_000});
            } else {
                await session.page.mouse.up();
                await session.page.waitForFunction(
                    () => document.querySelector<HTMLElement>('[role="dialog"]')?.textContent?.includes('Crop Pages') === true,
                    {timeout: 10_000},
                );
                await session.page.keyboard.press('Escape');
            }
            await session.page.waitForSelector(tool.overlaySelector, {
                hidden: true,
                timeout: 10_000,
            });
        }
    });

    it('keeps disabled selected toolbar controls visually selected on hover', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-disabled-selected-toolbar-${Date.now()}`,
        });

        await session.page.setViewport({
            deviceScaleFactor: 1,
            height: 1_152,
            width: 2_048,
        });
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-disabled-selected-toolbar-${Date.now()}.pdf`, 2);
        // A document that is still opening shows the tools the user selected,
        // disabled until it is ready. The New Tab screen has no document
        // toolbar, so the open is held to keep that state on screen while each
        // control is hovered.
        expect(
            await session.page.evaluate(
                (path) => window.__deferDocumentOpenForAutomation?.(path) ?? false,
                requireDocumentRef(fixturePath),
            ),
        ).toBe(true);
        onTestFinished(async () => {
            await session.page
                .evaluate((path) => window.__releaseDocumentOpenForAutomation?.(path) ?? false, requireDocumentRef(fixturePath))
                .catch(() => undefined);
        });
        void session.page
            .evaluate(async (path: string) => {
                const automationWindow = window as typeof window & {
                    __allowRendererFileOpenForAutomation?: (value: string) => Promise<void>;
                    __openFileDirect?: (value: string) => Promise<boolean>;
                };
                await automationWindow.__allowRendererFileOpenForAutomation?.(path);
                await automationWindow.__openFileDirect?.(path);
            }, fixturePath)
            .catch(() => undefined);
        await waitForFunctionInPage(
            session.page,
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('.toolbar-btn.is-active:disabled')).filter(
                    (button) => button.getBoundingClientRect().width > 0,
                ).length >= 3,
            {timeout: 10_000},
        );
        // Collapsed-toolbar copies of the same controls are in the DOM but not
        // laid out; only the controls a user can point at are sampled.
        const buttons = [];
        for (const handle of await session.page.$$('.toolbar-btn.is-active:disabled')) {
            if (await handle.boundingBox()) {
                buttons.push(handle);
            }
        }
        expect(buttons.length).toBeGreaterThanOrEqual(3);

        const visualSamples = [];
        for (const button of buttons) {
            await session.page.mouse.move(1, 1);
            await session.page.evaluate(async () => {
                await new Promise((resolve) => setTimeout(resolve, 180));
            });
            const before = await button.evaluate((element) => {
                const style = getComputedStyle(element);
                return {
                    backgroundColor: style.backgroundColor,
                    borderColor: style.borderColor,
                    boxShadow: style.boxShadow,
                };
            });
            await button.hover();
            await session.page.evaluate(async () => {
                await new Promise((resolve) => setTimeout(resolve, 180));
            });
            const after = await button.evaluate((element) => {
                const style = getComputedStyle(element);
                return {
                    backgroundColor: style.backgroundColor,
                    borderColor: style.borderColor,
                    boxShadow: style.boxShadow,
                };
            });
            visualSamples.push({
                after,
                before,
                label: await button.evaluate((element) => element.getAttribute('aria-label')),
            });
        }

        expect(
            visualSamples.every(
                (sample) =>
                    sample.after.backgroundColor === sample.before.backgroundColor &&
                    sample.after.borderColor === sample.before.borderColor &&
                    sample.after.boxShadow === sample.before.boxShadow,
            ),
            JSON.stringify(visualSamples),
        ).toBe(true);
    });

    it('keeps physical macOS Control-wheel scrolling and reserves Command-wheel for zoom', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-macos-wheel-modifiers-${Date.now()}`,
        });

        const isMac = await session.page.evaluate(() => /Mac|iPhone|iPad|iPod/i.test(navigator.platform));
        if (!isMac) {
            return;
        }

        await session.page.setViewport({
            deviceScaleFactor: 2,
            height: 900,
            width: 1_400,
        });
        const fixturePath =
            process.env.EVB_E2E_WHEEL_STRESS_PDF ??
            (await createMultiPageTextFixturePdf(`viewer-macos-wheel-modifiers-${Date.now()}.pdf`, 12));
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        const point = await session.page.evaluate(() => {
            const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host #pdf-viewer');
            if (!viewer) {
                return null;
            }
            viewer.scrollTop = 0;
            const samples: Array<{
                ctrlKey: boolean;
                defaultPrevented: boolean;
                metaKey: boolean;
            }> = [];
            const heartbeat = {
                lastAt: performance.now(),
                maxGapMs: 0,
                sampleCount: 0,
            };
            const heartbeatTimer = window.setInterval(() => {
                const now = performance.now();
                heartbeat.maxGapMs = Math.max(heartbeat.maxGapMs, now - heartbeat.lastAt);
                heartbeat.lastAt = now;
                heartbeat.sampleCount += 1;
            }, 25);
            viewer.addEventListener('wheel', (event) => {
                queueMicrotask(() =>
                    samples.push({
                        ctrlKey: event.ctrlKey,
                        defaultPrevented: event.defaultPrevented,
                        metaKey: event.metaKey,
                    }),
                );
            });
            const testWindow = window as Window & {
                __macWheelHeartbeat?: typeof heartbeat;
                __macWheelHeartbeatTimer?: number;
                __macWheelModifierSamples?: typeof samples;
            };
            testWindow.__macWheelHeartbeat = heartbeat;
            testWindow.__macWheelHeartbeatTimer = heartbeatTimer;
            testWindow.__macWheelModifierSamples = samples;
            const rect = viewer.getBoundingClientRect();
            return {
                x: Math.round(rect.left + rect.width / 2),
                y: Math.round(rect.top + rect.height / 2),
            };
        });
        expect(point).not.toBeNull();
        if (!point) {
            return;
        }

        const toolbarBefore = await getWorkspaceToolbarSnapshot(session.page);
        expect(toolbarBefore?.effectiveZoom).toBeTypeOf('number');
        await session.page.mouse.move(point.x, point.y);
        const controlStressStartedAt = Date.now();
        await session.page.keyboard.down('Control');
        for (let index = 0; index < 40; index += 1) {
            await session.page.mouse.wheel({deltaY: 240});
        }
        await session.page.keyboard.up('Control');
        const controlStressElapsedMs = Date.now() - controlStressStartedAt;
        await waitForFunctionInPage(
            session.page,
            () => (document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host #pdf-viewer')?.scrollTop ?? 0) > 20,
            {timeout: 5_000},
        );
        const toolbarAfterControl = await getWorkspaceToolbarSnapshot(session.page);

        await session.page.evaluate(() => {
            const samples: Array<{
                hasVisual: boolean;
                timeMs: number;
                visiblePageCount: number;
            }> = [];
            let active = true;
            const sample = () => {
                if (!active) {
                    return;
                }
                const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host #pdf-viewer');
                const viewerRect = viewer?.getBoundingClientRect() ?? null;
                const visiblePages = viewerRect
                    ? Array.from(viewer?.querySelectorAll<HTMLElement>('.page_container[data-page]') ?? []).filter((page) => {
                          const rect = page.getBoundingClientRect();
                          return rect.bottom > viewerRect.top && rect.top < viewerRect.bottom;
                      })
                    : [];
                // Canvas visibility and skeleton removal follow the committed
                // raster ([data-page-raster]); .page_container--rendered also
                // waits for text-layer hydration, which active-scroll deferral
                // intentionally holds until scroll/zoom motion settles.
                const hasVisual = visiblePages.some((page) => {
                    const renderLayer = page.querySelector<HTMLElement>('.page_canvas__render-layer');
                    const renderedCanvas = renderLayer?.querySelector<HTMLCanvasElement>('canvas');
                    const skeleton = page.querySelector<HTMLElement>('.document-page-skeleton');
                    const skeletonStyle = skeleton ? getComputedStyle(skeleton) : null;
                    const skeletonVisible = Boolean(
                        skeletonStyle &&
                        skeletonStyle.display !== 'none' &&
                        skeletonStyle.visibility !== 'hidden' &&
                        Number.parseFloat(skeletonStyle.opacity) > 0.01,
                    );
                    return (
                        Boolean(page.dataset.pageRaster) &&
                        !skeletonVisible &&
                        renderLayer !== null &&
                        getComputedStyle(renderLayer).visibility !== 'hidden' &&
                        renderedCanvas != null &&
                        renderedCanvas.width > 0 &&
                        renderedCanvas.height > 0
                    );
                });
                samples.push({
                    hasVisual,
                    timeMs: Math.round(performance.now()),
                    visiblePageCount: visiblePages.length,
                });
                requestAnimationFrame(sample);
            };
            const probeWindow = window as IMacWheelE2EWindow;
            probeWindow.__macWheelVisualProbe = {
                samples,
                stop() {
                    active = false;
                },
            };
            requestAnimationFrame(sample);
        });

        await session.page.keyboard.down('Meta');
        for (let index = 0; index < 16; index += 1) {
            await session.page.mouse.wheel({deltaY: -18});
            await new Promise((resolve) => setTimeout(resolve, 8));
        }
        await session.page.keyboard.up('Meta');
        await waitForWorkspaceToolbarSnapshot(
            session.page,
            {minEffectiveZoom: (toolbarAfterControl?.effectiveZoom ?? 0) + 0.005},
            {timeoutMs: 10_000},
        );
        await new Promise((resolve) => setTimeout(resolve, 700));
        const result = await session.page.evaluate(() => {
            const testWindow = window as IMacWheelE2EWindow;
            if (testWindow.__macWheelHeartbeatTimer !== undefined) {
                window.clearInterval(testWindow.__macWheelHeartbeatTimer);
            }
            testWindow.__macWheelVisualProbe?.stop();
            const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host #pdf-viewer');
            const viewerRect = viewer?.getBoundingClientRect() ?? null;
            const settledVisibleRenderedCount = viewerRect
                ? Array.from(viewer?.querySelectorAll<HTMLElement>('.page_container[data-page]') ?? []).filter((page) => {
                      const rect = page.getBoundingClientRect();
                      return (
                          rect.bottom > viewerRect.top &&
                          rect.top < viewerRect.bottom &&
                          page.classList.contains('page_container--rendered')
                      );
                  }).length
                : 0;
            return {
                heartbeat: testWindow.__macWheelHeartbeat ?? null,
                samples: testWindow.__macWheelModifierSamples ?? [],
                visualSamples: testWindow.__macWheelVisualProbe?.samples ?? [],
                scrollTop: viewer?.scrollTop ?? 0,
                settledVisibleRenderedCount,
            };
        });

        expect(toolbarAfterControl?.effectiveZoom).toBeCloseTo(toolbarBefore?.effectiveZoom ?? 0, 5);
        expectWithinTimingBudget(controlStressElapsedMs, 10_000, 'macOS Control-wheel stress');
        expect(result.heartbeat?.sampleCount ?? 0).toBeGreaterThan(0);
        expectWithinTimingBudget(result.heartbeat?.maxGapMs, 1_500, 'macOS Control-wheel heartbeat gap');
        expect(result.scrollTop).toBeGreaterThan(20);
        expect(
            result.samples.some((sample) => sample.ctrlKey && !sample.metaKey && !sample.defaultPrevented),
            JSON.stringify(result.samples),
        ).toBe(true);
        expect(
            result.samples.some((sample) => sample.metaKey && sample.defaultPrevented),
            JSON.stringify(result.samples),
        ).toBe(true);
        expect(result.visualSamples.length).toBeGreaterThan(5);
        expect(
            result.visualSamples.filter((sample) => !sample.hasVisual),
            JSON.stringify(result.visualSamples),
        ).toEqual([]);
        expect(result.settledVisibleRenderedCount).toBeGreaterThan(0);
    }, 120_000);

    it('keeps the PDF viewport scrollable, navigable, and scalable', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-pdf-smoke-${Date.now()}`,
        });

        const fixturePath = await createMultiPageTextFixturePdf(`viewer-smoke-${Date.now()}.pdf`, 4);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);

        const initial = await waitForViewerSmokeSnapshot(session);
        expect(initial.hostHeight).toBeGreaterThan(300);
        expect(initial.viewerHeight).toBeGreaterThan(300);
        expect(initial.firstPageHeight).toBeGreaterThan(300);
        expect(initial.firstPagePainted).toBe(true);
        expect(initial.visiblePages).toContain(1);

        const zoomed = await zoomInUntilScrollable(session, initial);
        expect(zoomed.scrollHeight).toBeGreaterThan(zoomed.clientHeight + 20);

        const scrollAttempt = await scrollToBottomOfPageOne(session);
        expect(scrollAttempt.maxScrollTop).toBeGreaterThan(20);

        await clickVisibleToolbarButton(session.page, 'Fit Height');
        await waitForFunctionInPage(
            session.page,
            (previousHeight: number) => {
                const pageElement = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active .workspace-host #pdf-viewer .page_container[data-page="1"]',
                );
                return Boolean(pageElement && Math.abs(pageElement.getBoundingClientRect().height - previousHeight) > 5);
            },
            {timeout: 5_000},
            zoomed.firstPageHeight,
        );

        await clickVisibleToolbarButton(session.page, 'Next Page');
        await waitForToolbarCurrentPage(session.page, 2);
        await waitForFunctionInPage(
            session.page,
            () => {
                const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host #pdf-viewer');
                if (!viewer) {
                    return false;
                }

                const viewerRect = viewer.getBoundingClientRect();
                const pageTwo = viewer.querySelector<HTMLElement>('.page_container[data-page="2"]');
                if (!pageTwo) {
                    return false;
                }

                const pageRect = pageTwo.getBoundingClientRect();
                return Math.min(pageRect.bottom, viewerRect.bottom) - Math.max(pageRect.top, viewerRect.top) > 100;
            },
            {timeout: 5_000},
        );
    });

    it('jumps to a distant page without flashing its skeleton', async () => {
        const {page} = sessionFixture.getSession();
        const fixturePath = await createMultiPageTextFixturePdf(`skeleton-flash-${Date.now()}.pdf`, 80);
        const targetPage = 60;
        await openPdfInApp(page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForViewportQuiet(page);

        // Every frame from the Enter that commits the jump: is the target's
        // skeleton on screen? A page that paints quickly should go from the
        // old page to its own content without the placeholder in between.
        await page.evaluate((target: number) => {
            const probe: ISkeletonFlashProbe = {
                frames: [],
                startedAt: null,
            };
            (window as ISkeletonFlashProbeWindow).__skeletonFlashProbe = probe;
            document.addEventListener(
                'keydown',
                (event) => {
                    if (event.key === 'Enter' && probe.startedAt === null) {
                        probe.startedAt = performance.now();
                    }
                },
                {capture: true},
            );
            const sample = () => {
                if (probe.startedAt !== null) {
                    const container = document.querySelector<HTMLElement>(
                        `.editor-pane.is-active #pdf-viewer .page_container[data-page="${target}"]`,
                    );
                    const skeleton = container?.querySelector<HTMLElement>('.document-page-skeleton') ?? null;
                    const style = skeleton ? window.getComputedStyle(skeleton) : null;
                    probe.frames.push({
                        elapsedMs: Math.round(performance.now() - probe.startedAt),
                        rendered: container?.classList.contains('page_container--rendered') === true,
                        skeletonVisible: Boolean(
                            style && style.display !== 'none' && style.visibility !== 'hidden' && Number.parseFloat(style.opacity) > 0.01,
                        ),
                    });
                }
                // Sample until the target paints; the wait below bounds a page
                // that never does.
                const done =
                    probe.frames.at(-1)?.rendered === true || (probe.startedAt !== null && performance.now() - probe.startedAt > 10_000);
                if (!done) {
                    requestAnimationFrame(sample);
                }
            };
            requestAnimationFrame(sample);
        }, targetPage);

        await goToPageViaToolbar(page, targetPage);
        await waitForFunctionInPage(
            page,
            () => ((window as ISkeletonFlashProbeWindow).__skeletonFlashProbe?.frames ?? []).some((frame) => frame.rendered),
            {timeout: 10_000},
        );
        const frames = await page.evaluate(() => (window as ISkeletonFlashProbeWindow).__skeletonFlashProbe?.frames ?? []);

        const earlySkeletonFrames = frames.filter((frame) => frame.skeletonVisible && frame.elapsedMs < 150);
        expect(earlySkeletonFrames, JSON.stringify(frames.slice(0, 40))).toEqual([]);
    });

    // R1, R3 in its weak form, L1 and L4 across a resize of the real window.
    // Viewport emulation reports different numbers to the renderer and leaves
    // the native window where it was, so it cannot produce the layout work a
    // person causes by dragging a window edge. Every property below is read
    // from the window: the rendered page indicator, the page rectangles that
    // cover the viewport, the viewport's own scroll range, and which toolbar
    // controls a click could reach.
    it('keeps the page, the fit and reachable chrome across a real window resize', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-window-resize-${Date.now()}`,
        });

        const fixturePath = await createMultiPageTextFixturePdf(`viewer-window-resize-${Date.now()}.pdf`, WINDOW_RESIZE_FIXTURE_PAGE_COUNT);
        // An earlier case in this file can leave viewport emulation in place,
        // and emulation reports its own size whatever the native window does.
        // The real window is the subject here, so the override goes first.
        await session.page.setViewport(null);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);

        // Setup. The resize is the action under test, so the mode switches do
        // not have to be driven through their controls.
        await requireWorkspaceCommand(session.page, 'handleFitWidth');
        if ((await getWorkspaceToolbarSnapshot(session.page))?.continuousScroll !== true) {
            await requireWorkspaceCommand(session.page, 'handleToggleContinuousScroll');
        }
        await waitForWorkspaceToolbarSnapshot(session.page, {
            continuousScroll: true,
            zoomMode: 'fit-width',
        });
        // The reading position is reached by scrolling, the way a person gets
        // to a page in a continuous document, so the resize acts on a viewport
        // the viewer placed itself.
        await scrollToPageWithWheel(session.page, WINDOW_RESIZE_ANCHOR_PAGE);
        await waitForViewportQuiet(session.page);

        const anchor = {
            needle: `Page ${WINDOW_RESIZE_ANCHOR_PAGE} sample text`,
            page: WINDOW_RESIZE_ANCHOR_PAGE,
        };
        const originalWindow = await readElectronWindowMetrics(session.page);
        onTestFinished(async () => {
            try {
                await session.command('windowResize', [originalWindow.contentSize.width, originalWindow.contentSize.height]);
            } catch (error) {
                console.warn(`[E2E window resize] Restoring the window size failed: ${getErrorMessage(error)}`);
            }
        });

        const before = await readWindowLayoutObservation(session, anchor);
        expect(before.anchorLineVisible, JSON.stringify(before)).toBe(true);
        expect(before.anchorLineText, JSON.stringify(before)).toContain(anchor.needle);

        const narrowWidth = Math.round(originalWindow.contentSize.width * WINDOW_RESIZE_NARROW_RATIO);
        const observeSettledLayout = async (label: string) => {
            await waitForViewerInteractive(session.page);
            await waitForViewportQuiet(session.page);
            const indicator = await readToolbarPageIndicator(session.page);
            const viewportPages = await readViewportPageObservation(session.page);
            const layout = await readWindowLayoutObservation(session, anchor);
            const workspaceBottomGap = await session.page.evaluate(() => {
                const workspace = [...document.querySelectorAll<HTMLElement>('.workspace-main')].find((element) => {
                    const rect = element.getBoundingClientRect();
                    return rect.width > 0 && rect.height > 0;
                });
                const status = document.querySelector<HTMLElement>('#editor-global-status-host');
                if (!workspace || !status) {
                    throw new Error('Workspace main or status bar is missing');
                }
                return status.getBoundingClientRect().top - workspace.getBoundingClientRect().bottom;
            });
            const evidence = JSON.stringify({
                label,
                layout,
                workspaceBottomGap,
                indicator: describeToolbarPageIndicator(indicator),
                viewportPages: viewportPages.pages,
            });

            expect(Math.abs(workspaceBottomGap), evidence).toBeLessThanOrEqual(1);

            // R1 and R3's weak form: the page the reader was on is still the
            // page the toolbar names and still the page the window shows.
            expect(indicator.renderedPage, evidence).toBe(WINDOW_RESIZE_ANCHOR_PAGE);
            expect(layout.anchorPageCoveredHeight, evidence).toBeGreaterThanOrEqual(
                0.25 * Math.min(layout.anchorPageHeight, layout.viewportHeight),
            );
            expect(layout.anchorLineVisible, evidence).toBe(true);
            // L1: fit-width leaves a uniform document no horizontal scroll range.
            expect(layout.horizontalScrollRange, evidence).toBeLessThanOrEqual(1);
            expect(layout.anchorPageWidth, evidence).toBeLessThanOrEqual(layout.viewportWidth + 1);
            // L4: every essential control is reachable, directly or through the
            // overflow menu.
            expect(layout.unreachableControls, evidence).toEqual([]);
            return layout;
        };

        await session.command('windowResize', [narrowWidth, originalWindow.contentSize.height]);
        const narrow = await observeSettledLayout('narrow');
        expect(narrow.contentWidth).toBe(narrowWidth);
        expect(narrow.viewportWidth).toBeLessThan(before.viewportWidth);

        await session.command('windowResize', [originalWindow.contentSize.width, originalWindow.contentSize.height]);
        const restored = await observeSettledLayout('restored');
        expect(restored.contentWidth).toBe(originalWindow.contentSize.width);
        expect(restored.anchorPageWidth).toBeGreaterThan(narrow.anchorPageWidth);
    });

    // R3 across a real window resize that leaves a fit-height page wider than
    // the viewport. The observer that relayouts runs after the window has
    // laid out, when the page has already moved to stay centred in the new
    // width, so the old viewport centre no longer names the page's centre.
    it('keeps a clipped fit-height page centred across a real window resize', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-fit-height-resize-${Date.now()}`,
        });
        const fixturePath = await createMultiPageTextFixturePdf(
            `viewer-fit-height-resize-${Date.now()}.pdf`,
            WINDOW_RESIZE_FIXTURE_PAGE_COUNT,
        );
        await session.page.setViewport(null);
        const originalWindow = await readElectronWindowMetrics(session.page);
        onTestFinished(async () => {
            try {
                await session.command('windowResize', [originalWindow.contentSize.width, originalWindow.contentSize.height]);
            } catch (error) {
                console.warn(`[E2E window resize] Restoring the window size failed: ${getErrorMessage(error)}`);
            }
        });
        await session.command('windowResize', [1_280, 1_000]);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await requireWorkspaceCommand(session.page, 'handleFitHeight');
        if ((await getWorkspaceToolbarSnapshot(session.page))?.continuousScroll !== true) {
            await requireWorkspaceCommand(session.page, 'handleToggleContinuousScroll');
        }
        await waitForWorkspaceToolbarSnapshot(session.page, {
            continuousScroll: true,
            zoomMode: 'fit-height',
        });
        await scrollToPageWithWheel(session.page, WINDOW_RESIZE_ANCHOR_PAGE);
        await waitForViewportQuiet(session.page);
        const anchor = {
            needle: `Page ${WINDOW_RESIZE_ANCHOR_PAGE} sample text`,
            page: WINDOW_RESIZE_ANCHOR_PAGE,
        };
        const observe = async (label: string) => {
            await waitForViewerInteractive(session.page);
            await waitForViewportQuiet(session.page);
            const layout = await readWindowLayoutObservation(session, anchor);
            const evidence = JSON.stringify({
                label,
                layout,
            });
            expect(layout.anchorLineVisible, evidence).toBe(true);
            expect(Math.abs(layout.anchorPageCentreOffset ?? Number.POSITIVE_INFINITY), evidence).toBeLessThanOrEqual(2);
            return layout;
        };

        const wide = await observe('wide');
        expect(wide.horizontalScrollRange).toBeLessThanOrEqual(1);
        // The narrow window clips the page on both sides, once in a single
        // resize and once in steps, as a window manager animates a resize.
        await session.command('windowResize', [600, 1_000]);
        const narrow = await observe('narrow');
        expect(narrow.anchorPageWidth, JSON.stringify(narrow)).toBeGreaterThan(narrow.viewportWidth);
        await session.command('windowResize', [1_280, 1_000]);
        await observe('restored');
        for (const width of [1_100, 900, 740, 600]) {
            await session.command('windowResize', [width, 1_000]);
        }
        await observe('narrow in steps');
    });

    it('preserves a user-established PDF viewport anchor through separate split-divider drags', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-pdf-split-resize-${Date.now()}`,
        });
        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-pdf-split-resize-${Date.now()}.pdf`, 8);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await requireWorkspaceCommand(session.page, 'handleFitWidth');
        await goToPageViaToolbar(session.page, 4);
        await nudgeActiveDocumentViewportWithWheel(session, 'pdf', 220);

        const sourcePaneId = await session.page.evaluate(
            () => document.querySelector<HTMLElement>('.editor-pane.is-active')?.dataset.editorPaneId ?? null,
        );
        expect(sourcePaneId).not.toBeNull();
        const userAnchor = await readSplitResizeViewportAnchor(session, sourcePaneId!, 'pdf');
        expect(userAnchor.scrollTop).toBeGreaterThan(0);
        expect(userAnchor.pageHeight).toBeGreaterThan(100);
        expect(userAnchor.readyVisiblePageCount).toBeGreaterThan(0);

        const retainedPaneId = await splitActivePaneWithEmptyEditor(session);
        expect(retainedPaneId).toBe(sourcePaneId);
        const afterSplit = await waitForSplitResizeViewportAnchor(session, retainedPaneId, 'pdf', userAnchor);
        expectSplitResizeAnchorPreserved(afterSplit, userAnchor);

        await dragEditorDividerToRatio(session, 0.32);
        const afterNarrowDrag = await waitForSplitResizeViewportAnchor(session, retainedPaneId, 'pdf', userAnchor);
        expectSplitResizeAnchorPreserved(afterNarrowDrag, userAnchor);
        expect(afterNarrowDrag.paneWidth).toBeLessThan(afterSplit.paneWidth - 100);

        await dragEditorDividerToRatio(session, 0.68);
        const afterWideDrag = await waitForSplitResizeViewportAnchor(session, retainedPaneId, 'pdf', userAnchor);
        expectSplitResizeAnchorPreserved(afterWideDrag, userAnchor);
        expect(afterWideDrag.paneWidth).toBeGreaterThan(afterNarrowDrag.paneWidth + 250);
    }, 90_000);

    it('resizes split panes with keyboard input and exposes search toggle state', async () => {
        const evidence = resolve('.devkit/lane-a-rux5', `input-${Date.now()}`);
        await mkdir(evidence, {recursive: true});
        const observations: unknown[] = [];
        const problems: string[] = [];
        let session = sessionFixture.getSession();
        onTestFinished(async () => {
            await session.page.screenshot({path: join(evidence, 'final.png')});
            await writeFile(
                join(evidence, 'observations.json'),
                JSON.stringify(
                    {
                        observations,
                        problems,
                    },
                    null,
                    2,
                ),
            );
        });
        const pdf = await PDFDocument.create();
        pdf.setCreationDate(new Date('2026-01-01T00:00:00Z'));
        pdf.setModificationDate(new Date('2026-01-01T00:00:00Z'));
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        for (let number = 1; number <= 8; number += 1) {
            const page = pdf.addPage([612, 792]);
            page.drawText(`Page ${number}`, {
                x: 50,
                y: 730,
                font,
                size: 18,
            });
            if (number === 4) {
                page.drawText('Valve valve valves v.lve', {
                    x: 50,
                    y: 680,
                    font,
                    size: 16,
                });
            }
            for (let line = 0; line < 24; line += 1) {
                page.drawText(`Reading line ${line + 1}`, {
                    x: 50,
                    y: 640 - line * 22,
                    font,
                    size: 14,
                });
            }
        }
        const fixturePath = join(evidence, 'keyboard-splits.pdf');
        await writeFile(fixturePath, await pdf.save());
        const toggleStates: Array<string | null> = [];
        for (const uiScale of ['default', 'compact', 'large'] as const) {
            for (const direction of ['right', 'down'] as const) {
                session = await sessionFixture.restart({clean: true});
                session.page.on('pageerror', (error) => problems.push(String(error)));
                session.page.on('console', (message) => {
                    if (['warning', 'error'].includes(message.type())) {
                        problems.push(message.text());
                    }
                });
                await session.page.evaluate(async (scale: 'default' | 'compact' | 'large') => {
                    const target = window as IE2EWindow;
                    await target.electronAPI!.settings.save({uiScale: scale});
                }, uiScale);
                await session.page.reload({waitUntil: 'domcontentloaded'});
                await session.command('windowResize', [900, 700]);
                await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
                await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
                if (uiScale === 'default' && direction === 'right') {
                    await ensureSidebarOpen(session.page);
                    await openDocumentSidebarTab(session.page, 'Search');
                    const sidebar = '.editor-pane.is-active [data-testid="document-sidebar"]';
                    const search = async (query: string, count: number) => {
                        const input = await session.page.waitForSelector(`${sidebar} .document-search-bar input`, {visible: true});
                        await clickAsUser(session.page, input!, {count: 3});
                        await session.page.keyboard.type(query);
                        await session.page.keyboard.press('Enter');
                        await waitForFunctionInPage(
                            session.page,
                            (root: string, expected: number) =>
                                document.querySelectorAll(`${root} .document-search-result`).length === expected &&
                                !document.querySelector(`${root} .document-search-results-spinner`),
                            {timeout: 15_000},
                            sidebar,
                            count,
                        );
                    };
                    await search('valve', 3);
                    for (const [label, count] of [
                        ['Match case', 2],
                        ['Whole word', 1],
                    ] as const) {
                        const selector = `${sidebar} button[aria-label="${label}"]`;
                        toggleStates.push(await session.page.$eval(selector, (button) => button.getAttribute('aria-pressed')));
                        await clickAsUser(session.page, selector);
                        await search('valve', count);
                        toggleStates.push(await session.page.$eval(selector, (button) => button.getAttribute('aria-pressed')));
                    }
                    await search('v.lve', 1);
                    const regex = `${sidebar} button[aria-label="Use regular expression"]`;
                    toggleStates.push(await session.page.$eval(regex, (button) => button.getAttribute('aria-pressed')));
                    await clickAsUser(session.page, regex);
                    await search('v.lve', 2);
                    toggleStates.push(await session.page.$eval(regex, (button) => button.getAttribute('aria-pressed')));
                    observations.push({toggleStates});
                    await clickToolbarButtonWhenEnabled(session.page, 'Toggle Sidebar');
                }
                await requireWorkspaceCommand(session.page, 'handleFitWidth');
                await goToPageViaToolbar(session.page, 4);
                await nudgeActiveDocumentViewportWithWheel(session, 'pdf', 220);
                const paneId = await session.page.$eval('.editor-pane.is-active', (pane) => (pane as HTMLElement).dataset.editorPaneId!);
                const userAnchor = await readSplitResizeViewportAnchor(session, paneId, 'pdf');
                await openNewPane(session.page, direction);
                expectSplitResizeAnchorPreserved(await waitForSplitResizeViewportAnchor(session, paneId, 'pdf', userAnchor), userAnchor);
                if (direction === 'down') {
                    // A resize keeps the window's top edge, and the OS shortens a
                    // window whose bottom would leave the work area. Start from the
                    // work area's top, where the full height fits.
                    await session.page.evaluate(() => window.moveTo(window.screenX, (screen as Screen & {availTop: number}).availTop));
                    const height = await session.page.evaluate(() =>
                        Math.min(1000, screen.availHeight - (window.outerHeight - window.innerHeight)),
                    );
                    await session.command('windowResize', [900, height]);
                }
                const anchor = await readSplitResizeViewportAnchor(session, paneId, 'pdf');
                const sash = '.editor-sash';
                const readGeometry = () =>
                    session.page.$eval(sash, (element) => {
                        const parent = element.parentElement!;
                        const first = parent.querySelector<HTMLElement>('.editor-split-pane-first')!;
                        const rect = first.getBoundingClientRect();
                        const split = parent.getBoundingClientRect();
                        return {
                            width: rect.width,
                            height: rect.height,
                            splitWidth: split.width,
                            splitHeight: split.height,
                            value: element.getAttribute('aria-valuenow'),
                            min: element.getAttribute('aria-valuemin'),
                            max: element.getAttribute('aria-valuemax'),
                            label: element.getAttribute('aria-label'),
                            controls: element.getAttribute('aria-controls'),
                            controlsExists: Boolean(document.getElementById(element.getAttribute('aria-controls') ?? '')),
                            focused: document.activeElement === element,
                        };
                    });
                const size = (geometry: Awaited<ReturnType<typeof readGeometry>>) =>
                    direction === 'right' ? geometry.width : geometry.height;
                await clickAsUser(session.page, sash);
                const before = await readGeometry();
                // Panes keep 320 px each. A split with less room than two of
                // them is shared evenly and its sash publishes equal bounds;
                // a small automation display can leave the vertical split so.
                const resizable = Number(before.max) > Number(before.min);
                if (!resizable) {
                    expect(
                        direction === 'right' ? before.splitWidth : before.splitHeight,
                        'only a split shorter than two panes is pinned',
                    ).toBeLessThan(2 * 320);
                }
                await session.page.keyboard.press(direction === 'right' ? 'ArrowRight' : 'ArrowDown');
                await waitForAnimationFrames(session.page, 2);
                const after = await readGeometry();
                observations.push({
                    uiScale,
                    direction,
                    before,
                    after,
                    anchor,
                    resizable,
                });
                if (resizable) {
                    expect(size(after)).toBeGreaterThan(size(before));
                } else {
                    expect(after, 'a pinned sash does not move').toEqual(before);
                }
                expect(after.focused).toBe(true);
                expect(after.label).toBeTruthy();
                expect(after.controlsExists).toBe(true);
                expectSplitResizeAnchorPreserved(await waitForSplitResizeViewportAnchor(session, paneId, 'pdf', anchor), anchor);
                await session.page.keyboard.press('Home');
                await waitForAnimationFrames(session.page, 2);
                const minimum = await readGeometry();
                expect(Number(minimum.value)).toBe(Number(minimum.min));
                await session.page.keyboard.press('End');
                await waitForAnimationFrames(session.page, 2);
                const maximum = await readGeometry();
                expect(Number(maximum.value)).toBe(Number(maximum.max));
                if (resizable) {
                    expect(size(maximum)).toBeGreaterThan(size(minimum));
                }
                expectSplitResizeAnchorPreserved(await waitForSplitResizeViewportAnchor(session, paneId, 'pdf', anchor), anchor);
                await session.page.keyboard.press('Tab');
                await session.page.keyboard.down('Shift');
                await session.page.keyboard.press('Tab');
                await session.page.keyboard.up('Shift');
                expect((await readGeometry()).focused).toBe(true);
                if (uiScale === 'default' && direction === 'right') {
                    const handle = await session.page.$(sash);
                    const rect = await handle!.boundingBox();
                    expect(rect).not.toBeNull();
                    const x = rect!.x + rect!.width / 2;
                    const y = rect!.y + rect!.height / 2;
                    await session.page.mouse.move(x, y);
                    await session.page.mouse.down();
                    await session.page.keyboard.press('Tab');
                    await session.page.mouse.move(x - 30, y);
                    await session.page.mouse.up();
                    await waitForAnimationFrames(session.page, 2);
                    const dragged = await readGeometry();
                    observations.push({
                        pointerAfterBlur: dragged,
                        pointerBeforeBlur: maximum,
                    });
                    expect(dragged.width).toBeLessThan(maximum.width);
                    expectSplitResizeAnchorPreserved(await waitForSplitResizeViewportAnchor(session, paneId, 'pdf', anchor), anchor);
                    await session.page.keyboard.down('Shift');
                    await session.page.keyboard.press('Tab');
                    await session.page.keyboard.up('Shift');
                    expect((await readGeometry()).focused).toBe(true);
                }
                const cdp = await session.page.createCDPSession();
                const tree = await cdp.send('Accessibility.getFullAXTree');
                expect(
                    tree.nodes.some(
                        (node) => node.role?.value === 'separator' && node.name?.value === after.label && node.value?.value !== undefined,
                    ),
                ).toBe(true);
                await writeFile(join(evidence, `${uiScale}-${direction}-accessibility.json`), JSON.stringify(tree, null, 2));
                await cdp.detach();
                await session.page.screenshot({path: join(evidence, `${uiScale}-${direction}.png`)});
                observations.push({
                    uiScale,
                    direction,
                    minimum,
                    maximum,
                });
            }
        }
        expect(toggleStates).toEqual(['false', 'true', 'false', 'true', 'false', 'true']);
        expect(problems).toEqual([]);
    }, 240_000);

    it('reaches later search matches through bounded next and previous windows', async () => {
        const session = await sessionFixture.restart({clean: true});
        const evidence = resolve('.devkit/lane-a-1020', session.name);
        await mkdir(evidence, {recursive: true});
        const problems: string[] = [];
        session.page.on('pageerror', (error) => problems.push(String(error)));
        session.page.on('console', (message) => {
            if (message.type() === 'warn' || message.type() === 'error') {
                problems.push(message.text());
            }
        });
        const pdf = await PDFDocument.create();
        pdf.setCreationDate(new Date('2026-01-01T00:00:00Z'));
        pdf.setModificationDate(new Date('2026-01-01T00:00:00Z'));
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        for (let number = 1; number <= 80; number++) {
            const page = pdf.addPage([612, 792]);
            const lines =
                number === 1
                    ? Array.from({length: 70}, (_, row) => `Inspection ${row + 1}: valve valve valve valve valve valve valve valve`)
                    : [`PLANT MANUAL PAGE ${number}${number === 64 || number === 80 ? ` valve LATER_DISTINCTIVE_${number}` : ''}`];
            lines.forEach((line, row) =>
                page.drawText(line, {
                    x: 40,
                    y: 752 - row * 9.7,
                    size: 8,
                    font,
                }),
            );
        }
        const fixturePath = createFixturePath('search-continuation.pdf');
        await writeFile(fixturePath, await pdf.save());
        await copyFile(fixturePath, join(evidence, 'fixture.pdf'));
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page);
        await openDocumentSidebarTab(session.page, 'Search');
        const sidebar = '.editor-pane.is-active [data-testid="document-sidebar"]';
        await clickAsUser(session.page, `${sidebar} .document-search-bar input`);
        await session.page.keyboard.type('valve');
        await session.page.keyboard.press('Enter');
        await waitForFunctionInPage(
            session.page,
            (root: string) => {
                const panel = document.querySelector(`${root} .document-search-results`);
                return (
                    panel?.querySelector('.document-search-results-header-summary')?.textContent?.includes('500') &&
                    !panel.querySelector('.document-search-results-spinner')
                );
            },
            {timeout: 15_000},
            sidebar,
        );
        const samples: unknown[] = [];
        const inspect = async (ordinal: number, pageNumber: number, text: string) => {
            const pageOrdinal = pageNumber === 1 ? ordinal + 1 : 1;
            await waitForFunctionInPage(
                session.page,
                (root: string, number: number, match: number) => {
                    const panel = document.querySelector(`${root} .document-search-results`);
                    const row = panel?.querySelector<HTMLElement>('.document-search-result.is-active');
                    return (
                        Number(row?.dataset.pageNumber) === number &&
                        row?.querySelector('.document-search-result-match')?.textContent === `Match ${match}` &&
                        !panel?.querySelector('.document-search-results-spinner')
                    );
                },
                {timeout: 15_000},
                sidebar,
                pageNumber,
                pageOrdinal,
            );
            await waitForToolbarCurrentPage(session.page, pageNumber);
            await waitForViewportQuiet(session.page, 500, 10_000);
            expect(isToolbarPageVisible(await readViewportPageObservation(session.page))).toBe(true);
            await waitForFunctionInPage(
                session.page,
                (number: number, text: string) => {
                    const viewer = document.querySelector('.editor-pane.is-active #pdf-viewer');
                    const page = viewer?.querySelector(`.page_container[data-page="${number}"]`);
                    const mark = page?.querySelector('.pdf-search-highlight--current');
                    const bounds = mark?.getBoundingClientRect();
                    const viewport = viewer?.getBoundingClientRect();
                    return (
                        page?.querySelector('.text-layer')?.textContent?.includes(text) &&
                        mark?.textContent === 'valve' &&
                        bounds &&
                        viewport &&
                        bounds.bottom > viewport.top &&
                        bounds.top < viewport.bottom
                    );
                },
                {timeout: 10_000},
                pageNumber,
                text,
            );
            const snapshot = await session.page.evaluate((root: string) => {
                const panel = document.querySelector(`${root} .document-search-results`);
                const row = panel?.querySelector<HTMLElement>('.document-search-result.is-active');
                return {
                    pageNumber: Number(row?.dataset.pageNumber),
                    text: row?.textContent,
                    retained: Number.parseInt(panel?.querySelector('.document-search-results-header-summary')?.textContent ?? '', 10),
                    rows: panel?.querySelectorAll('.document-search-result').length,
                };
            }, sidebar);
            samples.push(snapshot);
            expect(snapshot.pageNumber).toBe(pageNumber);
            expect(snapshot.text).toContain(text);
            expect(snapshot.retained).toBeLessThanOrEqual(500);
            expect(snapshot.rows).toBeLessThan(30);
        };
        // Select retained rows through the list; next/previous must cross windows.
        const jump = async (index: number, retained: number) => {
            const list = `${sidebar} .document-search-results-list`;
            const row = `${sidebar} .document-search-result[data-result-index="${index}"]`;
            await session.page.hover(list);
            await session.page.mouse.wheel({
                deltaY: await session.page.$eval(
                    list,
                    (node, index, retained) => (node.scrollHeight * index) / retained - node.scrollTop,
                    index,
                    retained,
                ),
            });
            await waitForFunctionInPage(session.page, (row: string) => Boolean(document.querySelector(row)), {timeout: 10_000}, row);
            await clickAsUser(session.page, row);
        };
        await inspect(0, 1, 'Inspection 1');
        const selectedText = await session.page.evaluateHandle(() => {
            const mark = document.querySelector('.editor-pane.is-active .pdf-search-highlight--current');
            if (!mark) {
                throw new Error('The initial current match is not painted');
            }
            const range = document.createRange();
            range.selectNodeContents(mark);
            return range;
        });
        await clickAsUser(session.page, `${sidebar} button[aria-label="Next match"]`);
        await inspect(1, 1, 'Inspection 1');
        expect(await selectedText.evaluate((range) => range.toString())).toBe('valve');
        await selectedText.dispose();
        await jump(499, 500);
        await clickAsUser(session.page, `${sidebar} button[aria-label="Next match"]`);
        await inspect(500, 1, 'Inspection 63');
        await jump(60, 62);
        await inspect(560, 64, 'LATER_DISTINCTIVE_64');
        await clickAsUser(session.page, `${sidebar} button[aria-label="Next match"]`);
        await inspect(561, 80, 'LATER_DISTINCTIVE_80');
        await session.page.screenshot({path: join(evidence, 'later-match.png')});
        await session.page.keyboard.press('Space');
        await inspect(0, 1, 'Inspection 1');
        await clickAsUser(session.page, `${sidebar} button[aria-label="Previous match"]`);
        await inspect(561, 80, 'LATER_DISTINCTIVE_80');
        await jump(437, 500);
        await inspect(499, 1, 'Inspection 63');
        await jump(0, 500);
        await clickAsUser(session.page, `${sidebar} button[aria-label="Previous match"]`);
        await inspect(61, 1, 'Inspection 8');
        await writeFile(
            join(evidence, 'observations.json'),
            JSON.stringify(
                {
                    samples,
                    problems,
                },
                null,
                2,
            ),
        );
        expect(problems).toEqual([]);
    }, 120_000);

    it('bounds painted search matches when native text offsets drift', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-search-drift-${Date.now()}`,
        });
        const evidence = resolve('.devkit/lane-a-r08', session.name);
        await mkdir(evidence, {recursive: true});
        const problems: string[] = [];
        session.page.on('pageerror', (error) => problems.push(String(error)));
        session.page.on('console', (message) => {
            if (['warning', 'error'].includes(message.type())) {
                problems.push(message.text());
            }
        });
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const page = pdf.addPage([612, 792]);
        const lines = ['PLANT MAINTENANCE MANUAL'];
        for (let row = 1; row <= 70; row++) {
            lines.push(`Inspection ${row}: valve valve valve valve valve valve valve valve`);
        }
        lines.forEach((line, index) =>
            page.drawText(line, {
                x: 40,
                y: 752 - index * 9.7,
                size: 8,
                font,
            }),
        );
        const fixturePath = createFixturePath('drifted-search-window.pdf');
        await writeFile(fixturePath, await pdf.save());
        await copyFile(fixturePath, join(evidence, 'fixture.pdf'));
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page);
        await openDocumentSidebarTab(session.page, 'Search');
        const sidebar = '.editor-pane.is-active [data-testid="document-sidebar"]';
        const search = async (query: string) => {
            await clickAsUser(session.page, `${sidebar} .document-search-bar input`, {count: 3});
            await session.page.keyboard.type(query);
            await session.page.keyboard.press('Enter');
            await waitForFunctionInPage(
                session.page,
                (root: string, query: string) => {
                    const panel = document.querySelector(`${root} .document-search-results`);
                    return Boolean(
                        panel &&
                        !panel.querySelector('.document-search-results-spinner') &&
                        panel.querySelector('.document-search-results-header-summary')?.textContent?.includes(query),
                    );
                },
                {timeout: 15_000},
                sidebar,
                query,
            );
        };
        await search('MAINTENANCE');
        const indexPath = getWorkingCopyDerivedPath(await getActiveWorkspaceWorkingCopyPath(session.page), 'search-index');
        const index = await readFile(indexPath);
        const revision = index.subarray(32, 32 + index.readUInt32LE(20)).toString('utf8');
        // Controlled extraction drift, using the unified WASM index boundary.
        await writeControlledSearchIndex(indexPath, revision, 1, [
            {
                pageNumber: 1,
                text: 'X' + lines.join('\n'),
            },
        ]);
        await search('valve');
        await waitForFunctionInPage(
            session.page,
            () => document.querySelectorAll('.editor-pane.is-active .pdf-search-highlight').length >= 500,
            {timeout: 15_000},
        );
        await session.page.evaluate(
            () => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))),
        );
        const painted = await session.page.$$eval('.editor-pane.is-active .pdf-search-highlight', (nodes) =>
            nodes.map((node) => ({
                text: node.textContent,
                current: node.classList.contains('pdf-search-highlight--current'),
            })),
        );
        const summary = await session.page.$eval(`${sidebar} .document-search-results-header-summary`, (node) => node.textContent);
        await session.page.screenshot({path: join(evidence, 'bounded-search.png')});
        await writeFile(
            join(evidence, 'observations.json'),
            JSON.stringify(
                {
                    painted,
                    summary,
                    problems,
                },
                null,
                2,
            ),
        );
        expect(summary).toContain('500');
        expect(painted).toHaveLength(500);
        expect(painted.every((match) => match.text === 'valve')).toBe(true);
        expect(painted.filter((match) => match.current)).toHaveLength(1);
        expect(problems).toEqual([]);
    }, 90_000);

    it('keeps CSS search highlight pixels when focus clears the other linked view', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-css-linked-search-${Date.now()}`,
        });
        const evidence = resolve('.devkit/lane-a-css-search', session.name);
        await mkdir(evidence, {recursive: true});
        const problems: string[] = [];
        session.page.on('pageerror', (error) => problems.push(String(error)));
        session.page.on('console', (message) => {
            if (['warning', 'error'].includes(message.type())) {
                problems.push(message.text());
            }
        });
        await session.page.evaluate(() => localStorage.setItem('pdfHighlightMode', 'css'));
        const fixturePath = await createMultiPageTextFixturePdf('css-linked-search.pdf', 2);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await splitActiveTabFromTabMenu(session.page, 'right');
        const paneIds = await session.page.$$eval('.editor-pane', (panes) =>
            panes.map((pane) => (pane as HTMLElement).dataset.editorPaneId!),
        );
        expect(paneIds).toHaveLength(2);
        const searchInPane = async (paneId: string) => {
            await activatePaneByTab(session.page, paneId);
            await ensureSidebarOpen(session.page);
            await openDocumentSidebarTab(session.page, 'Search');
            const root = `.editor-pane[data-editor-pane-id="${paneId}"]`;
            await clickAsUser(session.page, `${root} .document-search-bar input`);
            await session.page.keyboard.type('Page 1 sample text');
            await session.page.keyboard.press('Enter');
            await waitForFunctionInPage(
                session.page,
                (selector: string) =>
                    document.querySelector(`${selector} .document-search-result`)?.textContent?.includes('Page 1 sample text'),
                {timeout: 15_000},
                root,
            );
        };
        for (const paneId of paneIds) {
            await searchInPane(paneId);
        }
        const capture = async (label: string) => {
            const geometry = await session.page.evaluate(
                (ids: string[]) => ({
                    viewport: {
                        width: innerWidth,
                        height: innerHeight,
                    },
                    registry: [...CSS.highlights].map(([name, ranges]) => ({
                        name,
                        ranges: [...ranges].map((range) => {
                            const element = range.startContainer.parentElement;
                            return {
                                pane: element?.closest<HTMLElement>('.editor-pane')?.dataset.editorPaneId,
                                connected: element?.isConnected,
                                text: range.toString(),
                            };
                        }),
                    })),
                    scripts: [...document.scripts].map((script) => script.src).filter(Boolean),
                    panes: ids.map((id) => {
                        const pane = document.querySelector<HTMLElement>(`.editor-pane[data-editor-pane-id="${id}"]`)!;
                        const layer = pane.querySelector<HTMLElement>(
                            '.page_container[data-page="1"] .text-layer, .page_container[data-page="1"] .textLayer',
                        )!;
                        const rect = layer.getBoundingClientRect();
                        const paneRect = pane.getBoundingClientRect();
                        return {
                            id,
                            rect: {
                                left: Math.max(rect.left, paneRect.left),
                                right: Math.min(rect.right, paneRect.right),
                                top: Math.max(rect.top, paneRect.top),
                                bottom: Math.min(rect.bottom, paneRect.bottom),
                            },
                        };
                    }),
                }),
                paneIds,
            );
            const screenshot = await session.page.screenshot({path: join(evidence, `${label}.png`)});
            const pixels = await Promise.all(
                geometry.panes.map((pane) => countWarmHighlightPixels(screenshot, pane.rect, geometry.viewport, true)),
            );
            return {
                label,
                geometry,
                pixels,
            };
        };
        // Wait for the actual CSS range publication and a painted frame, not just result rows.
        await waitForFunctionInPage(session.page, () => (CSS.highlights.get('pdf-search-current-match')?.size ?? 0) > 0, {timeout: 15_000});
        await session.page.evaluate(
            () => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))),
        );
        const secondActive = await capture('second-query-active');
        await activatePaneByTab(session.page, paneIds[0]!);
        await session.page.evaluate(
            () => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))),
        );
        const firstActive = await capture('first-query-active');
        await clickAsUser(session.page, '.editor-pane.is-active .app-search-input-clear');
        await waitForFunctionInPage(session.page, () => document.querySelector('.editor-pane.is-active .document-search-result') === null, {
            timeout: 15_000,
        });
        await session.page.evaluate(
            () => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))),
        );
        const cleared = await capture('first-query-cleared');
        await writeFile(
            join(evidence, 'observations.json'),
            JSON.stringify(
                {
                    secondActive,
                    firstActive,
                    cleared,
                    problems,
                },
                null,
                2,
            ),
        );
        expect(secondActive.pixels[0]).toBe(0);
        expect(secondActive.pixels[1]).toBeGreaterThan(0);
        expect(firstActive.pixels[0]).toBeGreaterThan(0);
        expect(firstActive.pixels[1]).toBe(0);
        expect(cleared.pixels).toEqual([0, 0]);
        expect(problems).toEqual([]);
    }, 90_000);

    it('shared search explains an invalid regex and accepts a corrected query', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-query-error-${Date.now()}`,
        });
        const evidence = resolve('.devkit/lane-a-search', session.name);
        await mkdir(evidence, {recursive: true});
        const problems: string[] = [];
        session.page.on('pageerror', (error) => problems.push(String(error)));
        session.page.on('console', (message) => {
            if (['warning', 'error'].includes(message.type())) {
                problems.push(message.text());
            }
        });
        const fixturePath = await createMultiPageTextFixturePdf('query-error.pdf', 3);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page);
        await openDocumentSidebarTab(session.page, 'Search');
        const sidebar = '.editor-pane.is-active [data-testid="document-sidebar"]';
        await clickAsUser(session.page, `${sidebar} button[aria-label="Use regular expression"]`);
        await clickAsUser(session.page, `${sidebar} .document-search-bar input`);
        await session.page.keyboard.type('[');
        await session.page.keyboard.press('Enter');
        await waitForFunctionInPage(
            session.page,
            (root: string) => {
                const text = document.querySelector(`${root} .document-search-results`)?.textContent ?? '';
                return text.includes('Search unavailable') || text.includes('Check your regular expression');
            },
            {timeout: 15_000},
            sidebar,
        );
        const errorText = await session.page.$eval(`${sidebar} .document-search-results`, (node) => node.textContent);
        await session.page.screenshot({path: join(evidence, 'invalid-query.png')});
        await writeFile(
            join(evidence, 'invalid-query.json'),
            JSON.stringify(
                {
                    errorText,
                    problems,
                },
                null,
                2,
            ),
        );
        expect(errorText).toContain('Check your regular expression');
        expect(errorText).not.toContain('Search unavailable');
        await clickAsUser(session.page, `${sidebar} .document-search-bar input`, {count: 3});
        await session.page.keyboard.type('Page 3 sample text');
        await session.page.keyboard.press('Enter');
        await waitForFunctionInPage(
            session.page,
            (root: string) => document.querySelector(`${root} .document-search-result`)?.textContent?.includes('Page 3 sample text'),
            {timeout: 15_000},
            sidebar,
        );
        await clickAsUser(session.page, `${sidebar} .document-search-result`);
        await waitForFunctionInPage(
            session.page,
            () => document.querySelector('.editor-pane.is-active .page_container[data-page="3"] .pdf-search-highlight--current') !== null,
            {timeout: 15_000},
        );
        await session.page.screenshot({path: join(evidence, 'corrected-query.png')});
        expect(problems).toEqual([]);
    }, 90_000);

    it('shared search retains native partial-index coverage in results and cached searches', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-search-coverage-${Date.now()}`,
        });
        const evidence = resolve('.devkit/lane-a-search', session.name);
        await mkdir(evidence, {recursive: true});
        const problems: string[] = [];
        session.page.on('pageerror', (error) => problems.push(String(error)));
        session.page.on('console', (message) => {
            if (['warning', 'error'].includes(message.type())) {
                problems.push(message.text());
            }
        });
        const fixturePath = await createMultiPageTextFixturePdf('coverage.pdf', 4);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page);
        await openDocumentSidebarTab(session.page, 'Search');
        const sidebar = '.editor-pane.is-active [data-testid="document-sidebar"]';
        async function search(query: string) {
            await clickAsUser(session.page, `${sidebar} .document-search-bar input`, {count: 3});
            await session.page.keyboard.type(query);
            await session.page.keyboard.press('Enter');
            await waitForFunctionInPage(
                session.page,
                (root: string, query: string) => {
                    const panel = document.querySelector(`${root} .document-search-results`);
                    return Boolean(
                        panel &&
                        !panel.querySelector('.document-search-results-spinner') &&
                        (query === 'missing'
                            ? panel.textContent?.includes('No ')
                            : panel.querySelector('.document-search-result')?.textContent?.includes('Page 1 sample text')),
                    );
                },
                {timeout: 15_000},
                sidebar,
                query,
            );
        }
        await search('Page 1 sample text');
        const indexPath = getWorkingCopyDerivedPath(await getActiveWorkspaceWorkingCopyPath(session.page), 'search-index');
        const index = await readFile(indexPath);
        const revision = index.subarray(32, 32 + index.readUInt32LE(20)).toString('utf8');
        // Controlled admission setup: the same over-budget page marker
        // exercised by searchNativeErrorMapping, rather than a giant PDF.
        const partial = await writeControlledSearchIndex(indexPath, revision, 4, [
            {
                pageNumber: 1,
                text: 'Page 1 sample text',
            },
            {
                pageNumber: 2,
                overBudget: true,
            },
        ]);
        await writeFile(join(evidence, 'native-index.json'), JSON.stringify(partial));
        const coverageText = 'Only 1 of 4 pages were searched because the text index reached its size limit.';
        for (const query of ['sample', 'missing', 'sample']) {
            await search(query);
            const text = await session.page.$eval(`${sidebar} .document-search-results`, (node) => node.textContent);
            await writeFile(
                join(evidence, `query-${query}.json`),
                JSON.stringify({
                    query,
                    text,
                }),
            );
            await session.page.screenshot({path: join(evidence, `query-${query}.png`)});
            expect(text).toContain(coverageText);
            if (query === 'missing') {
                expect(text).toContain('No matches in the pages searched');
            } else {
                expect(text).toContain('Page 1 sample text');
            }
        }
        expect(problems).toEqual([]);
    }, 90_000);

    it('shared search preserves quoted inner spaces on a native DjVu source', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-quoted-source-${Date.now()}`,
        });
        const problems: string[] = [];
        session.page.on('pageerror', (error) => problems.push(String(error)));
        session.page.on('console', (message) => {
            if (['warning', 'error'].includes(message.type())) {
                problems.push(message.text());
            }
        });
        const fixturePath = createFixturePath('quoted-source.djvu');
        await copyFile(resolve('tests/fixtures/djvu/sources/bookmark-component-ids.djvu'), fixturePath);
        setDjvuPageTextInFile(fixturePath, 1, {
            type: 'page',
            xmin: 0,
            ymin: 0,
            xmax: 512,
            ymax: 512,
            children: [
                {
                    type: 'line',
                    xmin: 40,
                    ymin: 300,
                    xmax: 470,
                    ymax: 360,
                    children: [
                        {
                            type: 'word',
                            xmin: 40,
                            ymin: 300,
                            xmax: 150,
                            ymax: 360,
                            text: 'before',
                        },
                        {
                            type: 'word',
                            xmin: 170,
                            ymin: 300,
                            xmax: 280,
                            ymax: 360,
                            text: 'hello',
                        },
                        {
                            type: 'word',
                            xmin: 300,
                            ymin: 300,
                            xmax: 410,
                            ymax: 360,
                            text: 'after',
                        },
                    ],
                },
            ],
        });
        await openDjvuInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForDjvuLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await clickAsUser(session.page, '.editor-pane.is-active .djvu-banner-close');
        await ensureSidebarOpen(session.page);
        await openDocumentSidebarTab(session.page, 'Search');
        const sidebar = '.editor-pane.is-active [data-testid="document-sidebar"]';
        await clickAsUser(session.page, `${sidebar} .document-search-bar input`);
        await session.page.keyboard.type('" hello "');
        await session.page.keyboard.press('Enter');
        await waitForFunctionInPage(
            session.page,
            (root: string) => {
                const panel = document.querySelector(`${root} .document-search-results`);
                return Boolean(
                    panel &&
                    !panel.querySelector('.document-search-results-spinner') &&
                    (panel.querySelector('.document-search-results-header-summary') || panel.textContent?.includes('No results found')),
                );
            },
            {timeout: 15_000},
            sidebar,
        );
        const results = await session.page.$$eval(`${sidebar} .document-search-result`, (nodes) => nodes.map((node) => node.textContent));
        const evidence = resolve('.devkit/lane-a-search', session.name);
        await mkdir(evidence, {recursive: true});
        await session.page.screenshot({path: join(evidence, 'quoted-source.png')});
        await writeFile(join(evidence, 'quoted-source.json'), JSON.stringify(results));
        expect(results).toHaveLength(1);
        expect(results[0]).toContain('hello');
        expect(await session.page.$eval(`${sidebar} .document-search-results-header-summary`, (node) => node.textContent)).toContain(
            'for “ hello ”',
        );
        expect(await session.page.$eval(`${sidebar} .document-search-result-highlight`, (node) => node.textContent)).toBe(' hello ');
        expect(problems).toEqual([]);
    }, 90_000);

    it('exposes named sidebar tabs and navigates from a real search result', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-sidebar-search-${Date.now()}`,
        });

        const fixturePath = await createMultiPageTextFixturePdf(`viewer-sidebar-search-${Date.now()}.pdf`, 30);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page);

        const tabNames = await session.page.evaluate(() =>
            Array.from(document.querySelectorAll<HTMLElement>('.editor-pane.is-active [data-testid="document-sidebar"] [role="tab"]')).map(
                (tab) => tab.textContent?.trim() ?? '',
            ),
        );
        const commonTabOrder = ['Annotations', 'Pages', 'Bookmarks', 'Search'];
        expect(tabNames).toEqual(commonTabOrder);

        const sidebarTabs = await session.page.$$('.editor-pane.is-active [data-testid="document-sidebar"] [role="tab"]');
        expect(sidebarTabs).toHaveLength(4);
        await openDocumentSidebarTab(session.page, 'Search');

        await waitForFunctionInPage(
            session.page,
            () => {
                const input = document.querySelector<HTMLInputElement>(
                    '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-bar input',
                );
                return Boolean(input && input.getBoundingClientRect().width > 0);
            },
            {timeout: 10_000},
        );
        const searchInput = await session.page.$('.editor-pane.is-active [data-testid="document-sidebar"] .document-search-bar input');
        expect(searchInput).not.toBeNull();
        expect(
            await searchInput!.evaluate((input) => ({
                accessibleName: input.getAttribute('aria-label'),
                placeholder: input.getAttribute('placeholder'),
            })),
        ).toEqual({
            accessibleName: 'Search document',
            placeholder: 'Search...',
        });
        // Every page matches; the run lands on the first result, near the top.
        await searchInput!.type('sample text');
        await clickAsUser(session.page, SIDEBAR_SEARCH_RUN_BUTTON);

        const targetPage = 27;
        const targetText = `Page ${String(targetPage)} sample text`;
        await waitForFunctionInPage(
            session.page,
            () =>
                document
                    .querySelector<HTMLElement>(
                        '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results-header-summary',
                    )
                    ?.textContent?.trim()
                    .startsWith('30 results') === true,
            {timeout: 15_000},
        );
        await waitForToolbarCurrentPage(session.page, 1);
        // Setup: bring the distant result's row into the list's view.
        await session.page.evaluate(() => {
            const list = document.querySelector<HTMLElement>(
                '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results-list',
            );
            if (!list) {
                throw new Error('Search results list was not found');
            }
            list.scrollTop = list.scrollHeight;
            list.dispatchEvent(new Event('scroll'));
        });
        await waitForFunctionInPage(
            session.page,
            (text: string) =>
                Array.from(
                    document.querySelectorAll<HTMLElement>(
                        '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-result',
                    ),
                ).some((result) => result.textContent?.includes(text)),
            {timeout: 5_000},
            targetText,
        );
        await session.page.evaluate((text: string) => {
            const list = document.querySelector<HTMLElement>(
                '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results-list',
            );
            const result = Array.from(
                document.querySelectorAll<HTMLElement>('.editor-pane.is-active [data-testid="document-sidebar"] .document-search-result'),
            ).find((candidate) => candidate.textContent?.includes(text));
            if (!list || !result) {
                throw new Error('Search result target was not found');
            }
            list.scrollTop = Math.max(0, result.offsetTop - list.clientHeight / 2);
            list.dispatchEvent(new Event('scroll'));
        }, targetText);
        const findTargetRow = (text: string) => {
            const list = document.querySelector<HTMLElement>(
                '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results-list',
            );
            const result = Array.from(
                document.querySelectorAll<HTMLElement>('.editor-pane.is-active [data-testid="document-sidebar"] .document-search-result'),
            ).find((candidate) => candidate.textContent?.includes(text));
            if (!list || !result) {
                return null;
            }
            const listRect = list.getBoundingClientRect();
            const rect = result.getBoundingClientRect();
            return rect.top >= listRect.top && rect.bottom <= listRect.bottom
                ? {
                      x: rect.left + rect.width / 2,
                      y: rect.top + rect.height / 2,
                  }
                : null;
        };
        await waitForFunctionInPage(session.page, findTargetRow, {timeout: 5_000}, targetText);
        const resultPoint = await session.page.evaluate(findTargetRow, targetText);
        expect(resultPoint).not.toBeNull();
        const viewerCentre = await session.page.evaluate(() => {
            const rect = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host #pdf-viewer')?.getBoundingClientRect();
            return rect
                ? {
                      x: rect.left + rect.width / 2,
                      y: rect.top + rect.height / 2,
                  }
                : null;
        });
        expect(viewerCentre).not.toBeNull();

        // The reader is scrolling the document with the wheel when they pick
        // the distant result. Nothing that scroll does after the click may
        // carry the window off the result (R2).
        const fling = await startTrustedWheelFling(session.page, {
            ...viewerCentre!,
            initialDeltaY: 120,
            finalDeltaY: 6,
            durationMs: 2_000,
        });
        await delay(400);
        await session.page.mouse.click(resultPoint!.x, resultPoint!.y);
        await fling.finished;

        await waitForToolbarCurrentPage(session.page, targetPage);
        await waitForFunctionInPage(
            session.page,
            (pageNumber: number) => {
                const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host #pdf-viewer');
                const page = viewer?.querySelector<HTMLElement>(`.page_container[data-page="${String(pageNumber)}"]`) ?? null;
                const currentResult = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-result[aria-current="true"]',
                );
                if (!viewer || !page || !currentResult) {
                    return false;
                }
                const viewerRect = viewer.getBoundingClientRect();
                const pageRect = page.getBoundingClientRect();
                const canvas = page.querySelector<HTMLCanvasElement>('.page_canvas canvas, canvas');
                return (
                    Math.min(viewerRect.bottom, pageRect.bottom) - Math.max(viewerRect.top, pageRect.top) > 8 &&
                    Boolean(canvas && canvas.width > 0 && canvas.height > 0)
                );
            },
            {timeout: 15_000},
            targetPage,
        );
        // The result's highlight is drawn inside the viewport.
        await waitForFunctionInPage(
            session.page,
            (pageNumber: number) => {
                const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host #pdf-viewer');
                const viewerRect = viewer?.getBoundingClientRect();
                const highlights = Array.from(
                    viewer?.querySelectorAll<HTMLElement>(
                        `.page_container[data-page="${String(pageNumber)}"] :is(.pdf-search-highlight--current, .pdf-word-box--current)`,
                    ) ?? [],
                )
                    .map((highlight) => highlight.getBoundingClientRect())
                    .filter((rect) => rect.width > 0 && rect.height > 0);
                return (
                    Boolean(viewerRect) &&
                    highlights.length > 0 &&
                    highlights.every(
                        (rect) =>
                            rect.top >= viewerRect!.top - 1 &&
                            rect.bottom <= viewerRect!.bottom + 1 &&
                            rect.left >= viewerRect!.left - 1 &&
                            rect.right <= viewerRect!.right + 1,
                    )
                );
            },
            {timeout: 15_000},
            targetPage,
        );

        // Settled, the result's page is still on screen and the toolbar names
        // a page the window shows (R1).
        await waitForViewportQuiet(session.page);
        const settled = await readViewportPageObservation(session.page);
        const destination = settled.pages.find((entry) => entry.page === targetPage);
        expect(destination, JSON.stringify(settled)).toBeDefined();
        expect(destination!.coveredHeight, JSON.stringify(settled)).toBeGreaterThanOrEqual(
            VISIBLE_PAGE_MIN_COVERAGE_RATIO * Math.min(destination!.height, settled.viewportHeight),
        );
        expect(isToolbarPageVisible(settled), JSON.stringify(settled)).toBe(true);
    });

    const installCdpShortcutProbe = async (page: IElectronE2ESession['page']) => {
        await page.evaluate(() => {
            const target = window as Window & {__shortcutPrevented?: boolean[]};
            target.__shortcutPrevented = [];
            window.addEventListener(
                'keydown',
                (event) => {
                    setTimeout(() => target.__shortcutPrevented?.push(event.defaultPrevented), 0);
                },
                {capture: true},
            );
        });
        return async (key: string, code: string, keyCode: number, modifiers = process.platform === 'darwin' ? 4 : 2) => {
            const client = await page.createCDPSession();
            const event = {key, code, windowsVirtualKeyCode: keyCode, modifiers};
            try {
                await client.send('Input.dispatchKeyEvent', {type: 'rawKeyDown', ...event});
                await client.send('Input.dispatchKeyEvent', {type: 'keyUp', ...event});
            } finally {
                await client.detach();
            }
            await waitForFunctionInPage(
                page,
                () => ((window as Window & {__shortcutPrevented?: boolean[]}).__shortcutPrevented?.length ?? 0) > 0,
                {timeout: 5_000},
            );
            return page.evaluate(
                () => (window as Window & {__shortcutPrevented?: boolean[]}).__shortcutPrevented?.splice(0).some(Boolean) ?? false,
            );
        };
    };

    // A Windows reader typing in Russian pressed Ctrl+F and nothing opened:
    // Chromium reports the layout's letter, so the keydown says Ctrl+"а".
    it('opens search and the sidebar from Ctrl/Cmd shortcuts in a non-Latin layout', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-layout-shortcuts-${Date.now()}`,
        });
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-layout-shortcuts-${Date.now()}.pdf`, 4);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        const sidebar = '.editor-pane.is-active [data-testid="document-sidebar"]';
        const readSidebar = () =>
            session.page.evaluate((root: string) => {
                const panel = document.querySelector<HTMLElement>(root);
                const input = panel?.querySelector<HTMLInputElement>('.document-search-bar input') ?? null;
                const visible = (element: HTMLElement | null | undefined) => {
                    const rect = element?.getBoundingClientRect();
                    return Boolean(rect && rect.width > 0 && rect.height > 0);
                };
                return {
                    sidebarVisible: visible(panel),
                    searchVisible: visible(input),
                    searchFocused: Boolean(input && document.activeElement === input),
                };
            }, sidebar);
        // The keys a Russian layout produces, sent as trusted renderer input.
        // The page itself must claim the key: a key it leaves unhandled would
        // fall through to the desktop menu's own accelerator.
        const pressCyrillicShortcut = await installCdpShortcutProbe(session.page);
        expect(await readSidebar()).toMatchObject({sidebarVisible: false});

        expect(await pressCyrillicShortcut('а', 'KeyF', 70)).toBe(true);
        await waitForFunctionInPage(
            session.page,
            (root: string) => {
                const input = document.querySelector<HTMLInputElement>(`${root} .document-search-bar input`);
                return Boolean(input && input.getBoundingClientRect().width > 0 && document.activeElement === input);
            },
            {timeout: 10_000},
            sidebar,
        ).catch(() => undefined);
        expect(await readSidebar()).toEqual({sidebarVisible: true, searchVisible: true, searchFocused: true});

        // Ctrl+B outside the search field closes the sidebar again.
        await clickAsUser(session.page, '.editor-pane.is-active .workspace-host #pdf-viewer');
        expect(await pressCyrillicShortcut('и', 'KeyB', 66)).toBe(true);
        await waitForFunctionInPage(
            session.page,
            (root: string) => (document.querySelector<HTMLElement>(root)?.getBoundingClientRect().width ?? 0) === 0,
            {timeout: 10_000},
            sidebar,
        ).catch(() => undefined);
        expect(await readSidebar()).toMatchObject({sidebarVisible: false});

        // Edit > Find names the shortcut and opens the same field.
        await activateMenuItemAsUser(session.page, {accelerator: 'CmdOrCtrl+F'});
        await waitForFunctionInPage(
            session.page,
            (root: string) => {
                const input = document.querySelector<HTMLInputElement>(`${root} .document-search-bar input`);
                return Boolean(input && input.getBoundingClientRect().width > 0 && document.activeElement === input);
            },
            {timeout: 10_000},
            sidebar,
        ).catch(() => undefined);
        expect(await readSidebar()).toEqual({sidebarVisible: true, searchVisible: true, searchFocused: true});
    });

    // #1869: Shortcuts must match their exact modifier set so Shift+Cmd/Ctrl+B
    // does not toggle the sidebar and extra modifiers do not fire plain shortcuts.
    it('ignores extra modifiers on sidebar and search shortcuts', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-shortcut-modifiers-${Date.now()}`,
        });
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-shortcut-modifiers-${Date.now()}.pdf`, 2);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        const sidebar = '.editor-pane.is-active [data-testid="document-sidebar"]';
        const readSidebarVisible = () =>
            session.page.evaluate((root: string) => {
                const rect = document.querySelector<HTMLElement>(root)?.getBoundingClientRect();
                return Boolean(rect && rect.width > 0 && rect.height > 0);
            }, sidebar);

        const primaryMod = process.platform === 'darwin' ? 4 : 2;
        const pressChord = await installCdpShortcutProbe(session.page);

        await clickAsUser(session.page, '.editor-pane.is-active .workspace-host #pdf-viewer');
        expect(await readSidebarVisible()).toBe(false);

        // Shift+Cmd/Ctrl+B, Ctrl+Cmd+B, Alt+Shift+Cmd/Ctrl+B, and Shift+Cmd/Ctrl+F must not open the sidebar.
        expect(await pressChord('B', 'KeyB', 66, primaryMod | 8)).toBe(false);
        expect(await readSidebarVisible()).toBe(false);
        expect(await pressChord('b', 'KeyB', 66, 2 | 4)).toBe(false);
        expect(await readSidebarVisible()).toBe(false);
        expect(await pressChord('B', 'KeyB', 66, primaryMod | 1 | 8)).toBe(false);
        expect(await readSidebarVisible()).toBe(false);
        expect(await pressChord('F', 'KeyF', 70, primaryMod | 8)).toBe(false);
        expect(await readSidebarVisible()).toBe(false);

        // Exact Cmd/Ctrl+B opens the sidebar.
        expect(await pressChord('b', 'KeyB', 66, primaryMod)).toBe(true);
        await waitForFunctionInPage(
            session.page,
            (root: string) => (document.querySelector<HTMLElement>(root)?.getBoundingClientRect().width ?? 0) > 0,
            {timeout: 10_000},
            sidebar,
        );
        expect(await readSidebarVisible()).toBe(true);

        // Shift+Cmd/Ctrl+B must not close the open sidebar either.
        expect(await pressChord('B', 'KeyB', 66, primaryMod | 8)).toBe(false);
        expect(await readSidebarVisible()).toBe(true);

        // Exact Cmd/Ctrl+B closes the sidebar again.
        expect(await pressChord('b', 'KeyB', 66, primaryMod)).toBe(true);
        await waitForFunctionInPage(
            session.page,
            (root: string) => (document.querySelector<HTMLElement>(root)?.getBoundingClientRect().width ?? 0) === 0,
            {timeout: 10_000},
            sidebar,
        );
        expect(await readSidebarVisible()).toBe(false);
    });

    // #928 F6: a damaged search cache is rebuilt instead of failing the search.
    it('rebuilds a search index whose cached header claims an impossible record table', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-search-cache-${Date.now()}`,
        });
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-search-cache-${Date.now()}.pdf`, 4);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page);
        await openDocumentSidebarTab(session.page, 'Search');
        const sidebar = '.editor-pane.is-active [data-testid="document-sidebar"]';
        const search = async (query: string) => {
            const input = await session.page.waitForSelector(`${sidebar} .document-search-bar input`, {visible: true});
            await clickAsUser(session.page, input!);
            // Setup only: select the previous query so the typed one replaces it.
            await input!.evaluate((element) => element.select());
            await session.page.keyboard.type(query);
            await session.page.keyboard.press('Enter');
            // Provisional matches stream in while the index is still being
            // built; the spinner clears only once the search, and with it the
            // persisted index, is complete.
            await waitForFunctionInPage(
                session.page,
                (root: string, text: string) => {
                    const panel = document.querySelector(`${root} .document-search-results`);
                    return Boolean(
                        panel &&
                        !panel.querySelector('.document-search-results-spinner') &&
                        Array.from(panel.querySelectorAll<HTMLElement>('.document-search-result')).some((result) =>
                            result.textContent?.includes(text),
                        ),
                    );
                },
                {timeout: 15_000},
                sidebar,
                query,
            );
        };

        await search('Page 3 sample text');
        // Keep the header and revision of the index the search just built, and
        // claim the largest record table its count field can name, with none.
        const indexPath = getWorkingCopyDerivedPath(await getActiveWorkspaceWorkingCopyPath(session.page), 'search-index');
        const index = await readFile(indexPath);
        const forged = Buffer.from(index.subarray(0, 32 + index.readUInt32LE(20)));
        forged.writeUInt32LE(0xffff_ffff, 24);
        await writeFile(indexPath, forged);

        await search('Page 2 sample text');
    });

    it('runs regex and whole-word searches on a document over 200 pages', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-large-regex-search-${Date.now()}`,
        });

        const fixturePath = await createMultiPageTextFixturePdf(`viewer-large-regex-search-${Date.now()}.pdf`, 240);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page);
        await openDocumentSidebarTab(session.page, 'Search');

        const sidebar = '.editor-pane.is-active [data-testid="document-sidebar"]';
        const readSearchState = () =>
            session.page.evaluate(
                (root: string) => ({
                    busy: Boolean(document.querySelector(`${root} .document-search-results-spinner`)),
                    summary: document.querySelector(`${root} .document-search-results-header-summary`)?.textContent?.trim() ?? '',
                    firstGroupPage:
                        document.querySelector<HTMLElement>(`${root} .document-search-results-group-toggle`)?.dataset.pageNumber ?? null,
                    panelText: document.querySelector(`${root} .document-search-results`)?.textContent ?? '',
                }),
                sidebar,
            );
        const search = async (query: string, toggles: string[]) => {
            for (const label of toggles) {
                const toggle = await session.page.$(`${sidebar} .document-search-bar button[aria-label="${label}"]`);
                expect(toggle, `${label} toggle`).not.toBeNull();
                await clickAsUser(session.page, toggle!);
            }
            const input = await session.page.$(`${sidebar} .document-search-bar input`);
            expect(input).not.toBeNull();
            await clickAsUser(session.page, input!, {count: 3});
            await session.page.keyboard.press('Backspace');
            await input!.type(query);
            await session.page.keyboard.press('Enter');
            await waitForFunctionInPage(
                session.page,
                (root: string) => {
                    const panel = document.querySelector(`${root} .document-search-results`);
                    return (
                        Boolean(panel) &&
                        !panel!.querySelector('.document-search-results-spinner') &&
                        (Boolean(panel!.querySelector('.document-search-results-header-summary')) ||
                            /No results found|Search unavailable/u.test(panel!.textContent ?? ''))
                    );
                },
                {timeout: 60_000},
                sidebar,
            );
            return readSearchState();
        };

        const regex = await search('Page 23\\d sample', ['Use regular expression']);
        expect(regex.panelText).not.toContain('Search unavailable');
        expect(regex.summary).toMatch(/\b10\b/u);
        expect(regex.firstGroupPage).toBe('230');

        const partialWord = await search('Fixtur', ['Use regular expression', 'Whole word']);
        expect(partialWord.panelText).toContain('No results found');

        const wholeWord = await search('Fixture', []);
        expect(wholeWord.panelText).not.toContain('Search unavailable');
        expect(wholeWord.summary).toMatch(/\b240\b/u);
        expect(wholeWord.firstGroupPage).toBe('1');
    });

    // #928 F5: the page highlights what the desktop index found for a regex,
    // including a class that holds \W (PR #938 review).
    it.each([String.raw`caf\w`, String.raw`caf[^\W\d]`])(
        'highlights a regex match that needs a Unicode word character: %s',
        async (query) => {
            const session = await sessionFixture.restart({
                clean: true,
                sessionName: () => `e2e-viewer-unicode-regex-${Date.now()}`,
            });
            const pdf = await PDFDocument.create();
            const font = await pdf.embedFont(StandardFonts.Helvetica);
            pdf.addPage([612, 792]).drawText('Le café est noir', {
                font,
                size: 28,
                x: 72,
                y: 640,
            });
            const fixturePath = createFixturePath(`viewer-unicode-regex-${Date.now()}.pdf`);
            await writeFile(fixturePath, await pdf.save());
            await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
            await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
            await ensureSidebarOpen(session.page);
            await openDocumentSidebarTab(session.page, 'Search');
            const sidebar = '.editor-pane.is-active [data-testid="document-sidebar"]';
            await clickAsUser(
                session.page,
                (await session.page.waitForSelector(`${sidebar} .document-search-bar button[aria-label="Use regular expression"]`))!,
            );
            await clickAsUser(
                session.page,
                (await session.page.waitForSelector(`${sidebar} .document-search-bar input`, {visible: true}))!,
            );
            await session.page.keyboard.type(query);
            await session.page.keyboard.press('Enter');
            const result = await session.page.waitForSelector(`${sidebar} .document-search-result`, {
                visible: true,
                timeout: 30_000,
            });
            expect(await result!.evaluate((element) => element.textContent)).toContain('café');
            await clickAsUser(session.page, result!);

            const highlighted = await waitForFunctionInPage(
                session.page,
                () =>
                    Array.from(document.querySelectorAll<HTMLElement>('.editor-pane.is-active .pdf-search-highlight--current')).some(
                        (highlight) => highlight.getBoundingClientRect().width > 0,
                    ),
                {timeout: 15_000},
            ).then(
                () => true,
                () => false,
            );
            expect(highlighted, 'the match the results list shows is highlighted on the page').toBe(true);
        },
    );

    // #937: a page of thousands of text items gets its selectable text layer.
    it('builds the text layer of a page with thousands of text items', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-dense-text-layer-${Date.now()}`,
        });
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Courier);
        const page = pdf.addPage([2400, 3200]);
        for (let line = 0; line < 60; line += 1) {
            page.drawText(`${'aaaaaaaaa '.repeat(40)}${line}`, {
                font,
                size: 6,
                x: 10,
                y: 3180 - line * 20,
            });
        }
        const fixturePath = createFixturePath(`viewer-dense-text-layer-${Date.now()}.pdf`);
        await writeFile(fixturePath, await pdf.save());
        const openedAt = Date.now();
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);

        // The renderer drops a text layer that takes longer than its 15 s
        // stage limit, so a layer that is never ready is the failure.
        const ready = await waitForFunctionInPage(
            session.page,
            () =>
                document.querySelector(
                    '.editor-pane.is-active .page_container[data-page="1"] .textLayer[data-pdf-text-layer-ready="true"]',
                ) !== null,
            {timeout: 20_000},
        ).then(
            () => true,
            () => false,
        );
        console.info(`[iss937] dense text layer ready=${String(ready)} after ${String(Date.now() - openedAt)} ms`);
        expect(ready, 'the dense page has a selectable text layer').toBe(true);
    });

    it('finds text set in a non-embedded CJK font on a later page', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-cjk-cmap-search-${Date.now()}`,
        });

        const fixturePath = await createNonEmbeddedCjkSearchFixturePdf(`viewer-cjk-cmap-search-${Date.now()}.pdf`);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page);
        await openDocumentSidebarTab(session.page, 'Search');
        await waitForFunctionInPage(
            session.page,
            () => {
                const input = document.querySelector<HTMLInputElement>(
                    '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-bar input',
                );
                return Boolean(input && input.getBoundingClientRect().width > 0);
            },
            {timeout: 10_000},
        );
        const searchInput = await session.page.$('.editor-pane.is-active [data-testid="document-sidebar"] .document-search-bar input');
        expect(searchInput).not.toBeNull();
        await searchInput!.type(NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY);
        await clickAsUser(session.page, SIDEBAR_SEARCH_RUN_BUTTON);

        // The page's text is only readable through the CMap files shipped with
        // PDF.js. The Latin first page keeps the index from falling back to
        // another extractor, so a missing CMap shows "No results found".
        await waitForFunctionInPage(
            session.page,
            () => {
                const results = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results',
                );
                const spinner = results?.querySelector('.document-search-results-spinner');
                const summary = results?.querySelector('.document-search-results-header-summary');
                return Boolean(
                    results &&
                    !spinner &&
                    ((summary?.textContent?.trim().length ?? 0) > 0 || !results.querySelector('.document-search-results-list-shell')),
                );
            },
            {timeout: 30_000},
        );
        const searchOutcome = await session.page.evaluate(() => {
            const results = document.querySelector<HTMLElement>(
                '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results',
            );
            return {
                panel:
                    results?.innerText
                        .split('\n')
                        .map((line) => line.trim())
                        .find(Boolean) ?? '',
                resultPages: Array.from(results?.querySelectorAll<HTMLElement>('.document-search-results-group-toggle') ?? []).map(
                    (group) => group.dataset.pageNumber ?? '',
                ),
            };
        });
        expect(searchOutcome).toEqual({
            panel: expect.stringMatching(/^1 result/u),
            resultPages: ['2'],
        });
    });

    it('keeps a visible search result at its clicked position', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-search-result-position-${Date.now()}`,
        });

        const fixturePath = await createMultiPageTextFixturePdf(`viewer-search-result-position-${Date.now()}.pdf`, 12);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page);
        await openDocumentSidebarTab(session.page, 'Search');

        const searchInput = await session.page.$('.editor-pane.is-active [data-testid="document-sidebar"] .document-search-bar input');
        expect(searchInput).not.toBeNull();
        await searchInput!.type('sample text');
        await clickAsUser(session.page, SIDEBAR_SEARCH_RUN_BUTTON);

        const expectedSearchResultCount = 12;
        await waitForFunctionInPage(
            session.page,
            (expectedCount: number) => {
                const summary = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results-header-summary',
                );
                const searchingIndicator = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results-spinner',
                );
                return Boolean(summary?.textContent?.trim().startsWith(`${expectedCount} results`) && !searchingIndicator);
            },
            {timeout: 15_000},
            expectedSearchResultCount,
        );

        const targetText = 'Page 8 sample text';
        await session.page.evaluate(() => {
            const list = document.querySelector<HTMLElement>(
                '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results-list',
            );
            if (!list) {
                throw new Error('Search results list was not found');
            }
            list.scrollTop = (list.scrollHeight - list.clientHeight) * 0.35;
            list.dispatchEvent(new Event('scroll'));
        });
        await waitForFunctionInPage(
            session.page,
            (text: string) =>
                Array.from(
                    document.querySelectorAll<HTMLElement>(
                        '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-result',
                    ),
                ).some((result) => result.textContent?.includes(text)),
            {timeout: 5_000},
            targetText,
        );
        await session.page.evaluate((text: string) => {
            const list = document.querySelector<HTMLElement>(
                '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results-list',
            );
            const result = Array.from(
                document.querySelectorAll<HTMLElement>('.editor-pane.is-active [data-testid="document-sidebar"] .document-search-result'),
            ).find((candidate) => candidate.textContent?.includes(text));
            if (!list || !result) {
                throw new Error('Search result target was not found');
            }
            list.scrollTop = Math.max(0, result.offsetTop - list.clientHeight / 2);
            list.dispatchEvent(new Event('scroll'));
        }, targetText);

        const beforeClick = await session.page.evaluate((text: string) => {
            const list = document.querySelector<HTMLElement>(
                '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results-list',
            );
            const result = Array.from(
                document.querySelectorAll<HTMLElement>('.editor-pane.is-active [data-testid="document-sidebar"] .document-search-result'),
            ).find((candidate) => candidate.textContent?.includes(text));
            if (!list || !result) {
                throw new Error('Visible target search result was not found');
            }
            const listRect = list.getBoundingClientRect();
            const resultRect = result.getBoundingClientRect();
            return {
                listClientHeight: list.clientHeight,
                listScrollTop: list.scrollTop,
                resultCenterX: resultRect.left + resultRect.width / 2,
                resultCenterY: resultRect.top + resultRect.height / 2,
                resultBottomInList: resultRect.bottom - listRect.top,
                resultTopInList: resultRect.top - listRect.top,
            };
        }, targetText);
        expect(beforeClick.resultTopInList).toBeGreaterThan(40);
        expect(beforeClick.resultTopInList).toBeLessThan(beforeClick.listClientHeight - 40);
        expect(beforeClick.resultBottomInList).toBeLessThan(beforeClick.listClientHeight - 40);

        await session.page.mouse.click(beforeClick.resultCenterX, beforeClick.resultCenterY);
        await waitForFunctionInPage(
            session.page,
            (text: string) => {
                const current = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-result[aria-current="true"]',
                );
                return Boolean(current?.textContent?.includes(text));
            },
            {timeout: 15_000},
            targetText,
        );
        await waitForFunctionInPage(
            session.page,
            (text: string) =>
                new Promise<boolean>((resolve) => {
                    const readGeometry = () => {
                        const list = document.querySelector<HTMLElement>(
                            '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results-list',
                        );
                        const result = Array.from(
                            document.querySelectorAll<HTMLElement>(
                                '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-result',
                            ),
                        ).find((candidate) => candidate.textContent?.includes(text));
                        if (!list || !result) {
                            return null;
                        }
                        const listRect = list.getBoundingClientRect();
                        const resultRect = result.getBoundingClientRect();
                        return {
                            listScrollTop: list.scrollTop,
                            resultTopInList: resultRect.top - listRect.top,
                        };
                    };

                    const first = readGeometry();
                    if (!first) {
                        resolve(false);
                        return;
                    }
                    requestAnimationFrame(() => {
                        const second = readGeometry();
                        if (!second) {
                            resolve(false);
                            return;
                        }
                        requestAnimationFrame(() => {
                            const third = readGeometry();
                            resolve(
                                Boolean(
                                    third &&
                                    Math.abs(second.listScrollTop - third.listScrollTop) <= 0.5 &&
                                    Math.abs(second.resultTopInList - third.resultTopInList) <= 0.5,
                                ),
                            );
                        });
                    });
                }),
            {timeout: 5_000},
            targetText,
        );

        const afterClick = await session.page.evaluate((text: string) => {
            const list = document.querySelector<HTMLElement>(
                '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results-list',
            );
            const result = Array.from(
                document.querySelectorAll<HTMLElement>('.editor-pane.is-active [data-testid="document-sidebar"] .document-search-result'),
            ).find((candidate) => candidate.textContent?.includes(text));
            if (!list || !result) {
                throw new Error('Selected target search result was not found');
            }
            const listRect = list.getBoundingClientRect();
            const resultRect = result.getBoundingClientRect();
            return {
                listScrollTop: list.scrollTop,
                resultTopInList: resultRect.top - listRect.top,
            };
        }, targetText);

        expect(Math.abs(afterClick.listScrollTop - beforeClick.listScrollTop)).toBeLessThanOrEqual(1);
        expect(Math.abs(afterClick.resultTopInList - beforeClick.resultTopInList)).toBeLessThanOrEqual(1);
    });

    it('never presents an under-resolution thumbnail when the sidebar first opens', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-thumbnail-first-open-${Date.now()}`,
        });

        await session.page.setViewport({
            deviceScaleFactor: 2,
            height: 1_000,
            width: 1_200,
        });
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-thumbnail-first-open-${Date.now()}.pdf`, 12);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);

        await waitForFunctionInPage(session.page, () => {
            const sidebar = document.querySelector<HTMLElement>('.editor-pane.is-active [data-testid="document-sidebar"]');
            return !sidebar || getComputedStyle(sidebar).display === 'none';
        });

        await session.page.evaluate(() => {
            interface IProbeSample {
                cssWidth: number;
                elapsedMs: number;
                page: number;
                pixelWidth: number;
                presented: boolean;
                requiredPixelWidth: number;
                underResolution: boolean;
            }
            interface IProbeState {
                active: boolean;
                samples: IProbeSample[];
            }
            interface IProbeWindow extends Window {
                __thumbnailFirstOpenProbe?: IProbeState;
            }
            const probeWindow = window as IProbeWindow;
            const probe = {
                active: true,
                samples: [] as IProbeSample[],
            };
            const startedAt = performance.now();
            probeWindow.__thumbnailFirstOpenProbe = probe;
            const sample = () => {
                if (!probe.active) {
                    return;
                }
                const rail = document.querySelector<HTMLElement>('.editor-pane.is-active [data-pdf-thumbnail-drop-target] .pdf-thumbnails');
                const railRect = rail?.getBoundingClientRect() ?? null;
                const outputScale = Math.min(2, Math.max(1, window.devicePixelRatio || 1));
                if (rail && railRect && railRect.width > 0 && railRect.height > 0) {
                    for (const canvas of rail.querySelectorAll<HTMLCanvasElement>('.document-thumbnail-list__canvas-host canvas')) {
                        const item = canvas.closest<HTMLElement>('[data-thumbnail-page]');
                        const itemRect = item?.getBoundingClientRect() ?? null;
                        const canvasRect = canvas.getBoundingClientRect();
                        if (
                            !item ||
                            !itemRect ||
                            itemRect.bottom <= railRect.top ||
                            itemRect.top >= railRect.bottom ||
                            canvasRect.width <= 0
                        ) {
                            continue;
                        }
                        const presented = canvas.width > 0;
                        const requiredPixelWidth = Math.ceil(canvasRect.width * outputScale);
                        probe.samples.push({
                            cssWidth: Math.round(canvasRect.width),
                            elapsedMs: Math.round(performance.now() - startedAt),
                            page: Number(item.dataset.thumbnailPage),
                            pixelWidth: canvas.width,
                            presented,
                            requiredPixelWidth,
                            underResolution: presented && canvas.width < requiredPixelWidth,
                        });
                    }
                }
                requestAnimationFrame(sample);
            };
            requestAnimationFrame(sample);
        });

        await clickVisibleToolbarButton(session.page, 'Toggle Sidebar');
        await openDocumentSidebarTab(session.page, 'Pages');
        await waitForFunctionInPage(
            session.page,
            () => {
                const canvas = document.querySelector<HTMLCanvasElement>(
                    '.editor-pane.is-active [data-thumbnail-page="1"] .document-thumbnail-list__canvas-host canvas',
                );
                if (!canvas) {
                    return false;
                }
                const outputScale = Math.min(2, Math.max(1, window.devicePixelRatio || 1));
                return canvas.width >= Math.ceil(canvas.getBoundingClientRect().width * outputScale);
            },
            {timeout: 10_000},
        );
        await session.page.evaluate(async () => {
            await new Promise((resolve) => setTimeout(resolve, 200));
        });

        const firstOpenProbe = await session.page.evaluate(() => {
            interface IProbeSample {
                cssWidth: number;
                elapsedMs: number;
                page: number;
                pixelWidth: number;
                presented: boolean;
                requiredPixelWidth: number;
                underResolution: boolean;
            }
            interface IProbeState {
                active: boolean;
                samples: IProbeSample[];
            }
            interface IProbeWindow extends Window {
                __thumbnailFirstOpenProbe?: IProbeState;
            }
            const probeWindow = window as IProbeWindow;
            const probe = probeWindow.__thumbnailFirstOpenProbe;
            if (!probe) {
                throw new Error('Thumbnail first-open probe was not installed');
            }
            probe.active = false;
            return {
                firstPresented: probe.samples.find((sample) => sample.presented) ?? null,
                sampleCount: probe.samples.length,
                underResolution: probe.samples.filter((sample) => sample.underResolution),
            };
        });
        expect(firstOpenProbe.sampleCount, JSON.stringify(firstOpenProbe)).toBeGreaterThan(0);
        expect(firstOpenProbe.firstPresented, JSON.stringify(firstOpenProbe)).not.toBeNull();
        expect(firstOpenProbe.underResolution, JSON.stringify(firstOpenProbe)).toEqual([]);
    });

    it('toggles the visible thumbnail selection control through native keyboard activation', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-thumbnail-keyboard-selection-${Date.now()}`,
        });

        await session.page.setViewport({
            height: 800,
            width: 1_200,
        });
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-thumbnail-keyboard-selection-${Date.now()}.pdf`, 3);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page);
        await session.page.waitForSelector('.editor-pane.is-active [data-thumbnail-page="1"] .pdf-thumbnail-selection-toggle', {
            visible: true,
        });

        const selectionToggle = (page: number) =>
            `.editor-pane.is-active [data-thumbnail-page="${String(page)}"] .pdf-thumbnail-selection-toggle`;
        await clickAsUser(session.page, selectionToggle(2));
        expect(await session.page.$eval(selectionToggle(2), (element) => element.getAttribute('aria-pressed'))).toBe('true');

        await session.page.focus('.editor-pane.is-active [data-thumbnail-page="1"]');
        await session.page.keyboard.press('Tab');
        expect(await session.page.evaluate(() => document.activeElement?.matches('.pdf-thumbnail-selection-toggle'))).toBe(true);

        await session.page.keyboard.press('Space');
        expect(await session.page.$eval(selectionToggle(1), (element) => element.getAttribute('aria-pressed'))).toBe('true');
        expect(await session.page.$eval(selectionToggle(2), (element) => element.getAttribute('aria-pressed'))).toBe('true');
        expect((await getWorkspaceToolbarSnapshot(session.page))?.currentPage).toBe(1);

        await session.page.keyboard.press('Space');
        expect(await session.page.$eval(selectionToggle(1), (element) => element.getAttribute('aria-pressed'))).toBe('false');
        expect(await session.page.$eval(selectionToggle(2), (element) => element.getAttribute('aria-pressed'))).toBe('true');

        await session.page.keyboard.press('Enter');
        expect(await session.page.$eval(selectionToggle(1), (element) => element.getAttribute('aria-pressed'))).toBe('true');
        expect(await session.page.evaluate(() => document.activeElement?.matches('.pdf-thumbnail-selection-toggle'))).toBe(true);
    }, 90_000);

    it('activates a newly mounted distant thumbnail selection control', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-thumbnail-keyboard-virtualized-${Date.now()}`,
        });

        await session.page.setViewport({
            height: 600,
            width: 1_200,
        });
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-thumbnail-keyboard-virtualized-${Date.now()}.pdf`, 64);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page);
        const targetSelector = '.editor-pane.is-active [data-thumbnail-page="64"]';
        const targetToggleSelector = `${targetSelector} .pdf-thumbnail-selection-toggle`;
        await session.page.waitForSelector('.editor-pane.is-active [data-thumbnail-page="1"]', {visible: true});

        const initialTargetCount = await session.page.$$eval(targetSelector, (elements) => elements.length);
        expect(initialTargetCount).toBe(0);

        await goToPageViaToolbar(session.page, 64);
        await waitForWorkspaceToolbarSnapshot(session.page, {currentPage: 64}, {timeoutMs: 15_000});
        await session.page.waitForSelector(targetToggleSelector, {visible: true});
        expect(await session.page.$$eval(targetSelector, (elements) => elements.length)).toBe(1);
        expect(await session.page.$$eval(targetToggleSelector, (elements) => elements.length)).toBe(1);

        await session.page.focus(targetSelector);
        await session.page.keyboard.press('Tab');
        expect(
            await session.page.evaluate(() =>
                document.activeElement?.matches('[data-thumbnail-page="64"] .pdf-thumbnail-selection-toggle'),
            ),
        ).toBe(true);
        await session.page.keyboard.press('Space');
        expect(await session.page.$eval(targetToggleSelector, (element) => element.getAttribute('aria-pressed'))).toBe('true');
        expect((await getWorkspaceToolbarSnapshot(session.page))?.currentPage).toBe(64);
    }, 90_000);

    it('shapes the thumbnail slots of a book of two-page spreads like its spreads', async () => {
        // Every slot was an A4 portrait slot, so each landscape spread sat in
        // a tall card with blank bands above and below it.
        const session = sessionFixture.getSession();
        await session.page.setViewport({
            deviceScaleFactor: 1,
            height: 1_000,
            width: 1_300,
        });
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        for (let number = 1; number <= 6; number += 1) {
            const page = pdf.addPage([793, 566]);
            page.drawRectangle({
                x: 0,
                y: 0,
                width: 793,
                height: 566,
                color: rgb(0.85, 0.85, 0.85),
            });
            page.drawText(`Spread ${number}`, {
                x: 60,
                y: 480,
                font,
                size: 32,
            });
        }
        const fixturePath = createFixturePath(`viewer-landscape-spreads-${Date.now()}.pdf`);
        await writeFile(fixturePath, await pdf.save());
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page);
        await openDocumentSidebarTab(session.page, 'Pages');
        // The slot takes the document's shape once its pages are measured;
        // on the portrait slot this wait runs out.
        await waitForFunctionInPage(
            session.page,
            () => {
                const frame = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active [data-thumbnail-page="1"] [data-document-thumbnail-frame]',
                );
                if (!frame?.querySelector('canvas')) {
                    return false;
                }
                const rect = frame.getBoundingClientRect();
                return Math.abs(rect.width / rect.height - 793 / 566) < 0.1;
            },
            {timeout: 15_000},
        );
        const slot = await session.page.evaluate(() => {
            const frame = document.querySelector<HTMLElement>(
                '.editor-pane.is-active [data-thumbnail-page="1"] [data-document-thumbnail-frame]',
            )!;
            const canvas = frame.querySelector('canvas')!.getBoundingClientRect();
            const style = getComputedStyle(frame);
            const frameRect = frame.getBoundingClientRect();
            return {
                frameWidth:
                    frameRect.width -
                    parseFloat(style.borderLeftWidth) -
                    parseFloat(style.paddingLeft) -
                    parseFloat(style.borderRightWidth) -
                    parseFloat(style.paddingRight),
                frameHeight:
                    frameRect.height -
                    parseFloat(style.borderTopWidth) -
                    parseFloat(style.paddingTop) -
                    parseFloat(style.borderBottomWidth) -
                    parseFloat(style.paddingBottom),
                pageWidth: canvas.width,
                pageHeight: canvas.height,
            };
        });
        // The spread fills its slot both ways: no blank band above or below.
        expect(slot.frameWidth / slot.frameHeight, JSON.stringify(slot)).toBeCloseTo(793 / 566, 1);
        expect(Math.abs(slot.pageWidth - slot.frameWidth), JSON.stringify(slot)).toBeLessThanOrEqual(2);
        expect(Math.abs(slot.pageHeight - slot.frameHeight), JSON.stringify(slot)).toBeLessThanOrEqual(2);
    });

    it('fits explicitly navigated mixed-size pages without thumbnail overlap', async () => {
        const session = sessionFixture.getSession();

        await session.page.setViewport({
            deviceScaleFactor: 1,
            height: 1_000,
            width: 1_300,
        });
        const fixturePath = await createMixedSizeTextFixturePdf(`viewer-mixed-size-pages-${Date.now()}.pdf`);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page);
        await openDocumentSidebarTab(session.page, 'Pages');
        await callWorkspaceCommand(session.page, 'handleViewModeSingle');
        const initialSnapshot = await getWorkspaceToolbarSnapshot(session.page);
        if (initialSnapshot?.continuousScroll !== true) {
            await callWorkspaceCommand(session.page, 'handleToggleContinuousScroll');
            await waitForWorkspaceToolbarSnapshot(session.page, {continuousScroll: true});
        }
        // Fit only after the sidebar has finished sliding open: a fit taken
        // mid-slide uses a viewer 1 px wider than the settled one, and the
        // app re-fits once the slide ends.
        await waitForFunctionInPage(
            session.page,
            () => {
                const sidebar = document.querySelector<HTMLElement>('.editor-pane.is-active .sidebar-wrapper:not(.is-closed)');
                return sidebar !== null && sidebar.getAnimations().length === 0;
            },
            {timeout: 15_000},
        );
        await callWorkspaceCommand(session.page, 'handleFitWidth');
        await waitForFunctionInPage(
            session.page,
            () => {
                const first = document.querySelector<HTMLCanvasElement>(
                    '.editor-pane.is-active [data-thumbnail-page="1"] .document-thumbnail-list__canvas-host canvas',
                );
                const fourth = document.querySelector<HTMLCanvasElement>(
                    '.editor-pane.is-active [data-thumbnail-page="4"] .document-thumbnail-list__canvas-host canvas',
                );
                return Boolean(first && fourth);
            },
            {timeout: 15_000},
        );

        // ADR 0006/L1 uses one continuous scale set by the widest page, so
        // this first page is expected to be narrower than page 2.
        await waitForFunctionInPage(
            session.page,
            () => {
                const page = document.querySelector<HTMLElement>('.editor-pane.is-active .page_container[data-page="1"]');
                const canvas = page?.querySelector<HTMLCanvasElement>('.page_canvas canvas, canvas') ?? null;
                return Boolean(page && canvas && canvas.width > 0 && canvas.height > 0);
            },
            {timeout: 15_000},
        );
        const pageOneWidth = await session.page.evaluate(() => {
            const page = document.querySelector<HTMLElement>('.editor-pane.is-active .page_container[data-page="1"]');
            if (!page) {
                throw new Error('Mixed-size page 1 is not mounted after rendering');
            }
            return page.getBoundingClientRect().width;
        });
        const pageOneSnapshot = await waitForWorkspaceToolbarSnapshot(
            session.page,
            {
                currentPage: 1,
                zoomMode: 'fit-width',
            },
            {timeoutMs: 15_000},
        );
        const thumbnailGeometry = await session.page.evaluate(() => {
            const items = Array.from(document.querySelectorAll<HTMLElement>('.editor-pane.is-active [data-thumbnail-page]')).sort(
                (left, right) => Number(left.dataset.thumbnailPage) - Number(right.dataset.thumbnailPage),
            );
            const rows = items.map((item) => {
                const rect = item.getBoundingClientRect();
                const frame = item.querySelector<HTMLElement>('[data-document-thumbnail-frame]')!;
                const canvas = frame.querySelector('canvas');
                const frameRect = frame.getBoundingClientRect();
                const canvasRect = canvas?.getBoundingClientRect();
                const style = getComputedStyle(frame);
                return {
                    bottom: rect.bottom,
                    page: Number(item.dataset.thumbnailPage),
                    top: rect.top,
                    // A full-page thumbnail must fit inside the padded frame,
                    // including a tall portrait page in a fixed portrait slot.
                    contentOverflow: canvasRect
                        ? Math.max(
                              frameRect.left + parseFloat(style.borderLeftWidth) + parseFloat(style.paddingLeft) - canvasRect.left,
                              frameRect.top + parseFloat(style.borderTopWidth) + parseFloat(style.paddingTop) - canvasRect.top,
                              canvasRect.right - frameRect.right + parseFloat(style.borderRightWidth) + parseFloat(style.paddingRight),
                              canvasRect.bottom - frameRect.bottom + parseFloat(style.borderBottomWidth) + parseFloat(style.paddingBottom),
                          )
                        : null,
                    // The page box carries the visible edge, so it must hug the
                    // rendered page and fill the slot along one axis.
                    pageEdgeGap:
                        canvas && canvasRect
                            ? Math.max(
                                  Math.abs(canvasRect.width - (canvasRect.height * canvas.width) / canvas.height),
                                  Math.min(
                                      frameRect.width -
                                          parseFloat(style.borderLeftWidth) -
                                          parseFloat(style.paddingLeft) -
                                          parseFloat(style.borderRightWidth) -
                                          parseFloat(style.paddingRight) -
                                          canvasRect.width,
                                      frameRect.height -
                                          parseFloat(style.borderTopWidth) -
                                          parseFloat(style.paddingTop) -
                                          parseFloat(style.borderBottomWidth) -
                                          parseFloat(style.paddingBottom) -
                                          canvasRect.height,
                                  ),
                              )
                            : null,
                };
            });
            return {
                overlaps: rows.slice(1).filter((row, index) => row.top < rows[index]!.bottom - 0.5),
                rows,
            };
        });
        expect(thumbnailGeometry.rows).toHaveLength(4);
        expect(thumbnailGeometry.overlaps, JSON.stringify(thumbnailGeometry)).toEqual([]);
        for (const row of thumbnailGeometry.rows) {
            expect(row.contentOverflow, `page ${row.page} has a rendered thumbnail`).not.toBeNull();
            expect(row.contentOverflow, `page ${row.page} fits its thumbnail frame`).toBeLessThanOrEqual(1);
            expect(row.pageEdgeGap, `page ${row.page} edge hugs its thumbnail`).toBeLessThanOrEqual(1);
        }

        await clickAsUser(session.page, '.editor-pane.is-active [data-thumbnail-page="2"]');
        await waitForWorkspaceToolbarSnapshot(session.page, {currentPage: 2}, {timeoutMs: 15_000});
        await waitForFunctionInPage(
            session.page,
            () => {
                const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active #pdf-viewer');
                const pageTrack = viewer?.querySelector<HTMLElement>('[data-pdf-page-track]') ?? null;
                const page = viewer?.querySelector<HTMLElement>('.page_container[data-page="2"]') ?? null;
                const canvas = page?.querySelector<HTMLCanvasElement>('.page_canvas canvas, canvas') ?? null;
                if (!pageTrack || !page || !canvas || canvas.width <= 0 || canvas.height <= 0) {
                    return false;
                }
                const pageTrackStyle = getComputedStyle(pageTrack);
                const pageTrackContentWidth =
                    pageTrack.clientWidth -
                    (Number.parseFloat(pageTrackStyle.paddingInlineStart) || 0) -
                    (Number.parseFloat(pageTrackStyle.paddingInlineEnd) || 0);
                return pageTrackContentWidth > 0 && Math.abs(page.getBoundingClientRect().width - pageTrackContentWidth) <= 2;
            },
            {timeout: 15_000},
        );
        const pageTwoGeometry = await session.page.evaluate(() => {
            const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active #pdf-viewer');
            const pageTrack = viewer?.querySelector<HTMLElement>('[data-pdf-page-track]') ?? null;
            const page = viewer?.querySelector<HTMLElement>('.page_container[data-page="2"]') ?? null;
            if (!pageTrack || !page) {
                throw new Error('Mixed-size page 2 geometry is unavailable after navigation');
            }
            const pageTrackStyle = getComputedStyle(pageTrack);
            const pageTrackContentWidth =
                pageTrack.clientWidth -
                (Number.parseFloat(pageTrackStyle.paddingInlineStart) || 0) -
                (Number.parseFloat(pageTrackStyle.paddingInlineEnd) || 0);
            return {
                pageTrackContentWidth,
                pageWidth: page.getBoundingClientRect().width,
            };
        });
        expect(Math.abs(pageTwoGeometry.pageWidth - pageTwoGeometry.pageTrackContentWidth)).toBeLessThanOrEqual(2);
        expect(pageOneWidth).toBeLessThan(pageTwoGeometry.pageWidth);
        expect(Math.abs(pageOneWidth - pageTwoGeometry.pageWidth * (612 / 920))).toBeLessThanOrEqual(2);
        const pageTwoSnapshotDeadline = Date.now() + 15_000;
        let pageTwoSnapshot = await getWorkspaceToolbarSnapshot(session.page);
        while (
            !pageTwoSnapshot ||
            pageTwoSnapshot.currentPage !== 2 ||
            pageTwoSnapshot.zoomMode !== 'fit-width' ||
            pageTwoSnapshot.effectiveZoom !== pageOneSnapshot.effectiveZoom
        ) {
            if (Date.now() >= pageTwoSnapshotDeadline) {
                throw new Error(
                    `Mixed-size page 2 fit-width snapshot did not settle: ${JSON.stringify({
                        pageOneSnapshot,
                        pageTwoSnapshot,
                    })}`,
                );
            }
            await new Promise((resolve) => setTimeout(resolve, 25));
            pageTwoSnapshot = await getWorkspaceToolbarSnapshot(session.page);
        }

        expect(pageOneSnapshot.zoomMode).toBe('fit-width');
        expect(pageTwoSnapshot.zoomMode).toBe('fit-width');
        expect(pageTwoSnapshot.effectiveZoom).toBe(pageOneSnapshot.effectiveZoom);
    });

    it('repaints visible pages and thumbnails after opening the sidebar at DPR 2', async () => {
        onTestFinished(() =>
            sessionFixture
                .restart({
                    clean: true,
                    extraEnv: {EVB_AUTOMATION_DEVICE_SCALE_FACTOR: '1'},
                })
                .then(() => {}),
        );
        const session = await sessionFixture.restart({
            clean: true,
            extraEnv: {EVB_AUTOMATION_DEVICE_SCALE_FACTOR: '2'},
        });
        const {page} = session;
        await page.setViewport({
            width: 1200,
            height: 1600,
            deviceScaleFactor: 2,
        });
        const fixture = await createMultiPageTextFixturePdf(`sidebar-raster-replacement-${Date.now()}.pdf`, 36);
        onTestFinished(() => rm(fixture, {force: true}));
        await openPdfInApp(page, fixture, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForViewportQuiet(page);
        expect(await page.evaluate(() => devicePixelRatio)).toBe(2);
        await ensureSidebarOpen(page);
        await openDocumentSidebarTab(page, 'Pages');
        await expect
            .poll(
                () =>
                    page.evaluate(() => {
                        const viewport = document.querySelector<HTMLElement>('.editor-pane.is-active #pdf-viewer')!;
                        const bounds = viewport.getBoundingClientRect();
                        const visible = [...viewport.querySelectorAll<HTMLElement>('.page_container[data-page]')].filter((element) => {
                            const box = element.getBoundingClientRect();
                            return box.top < bounds.bottom && box.bottom > bounds.top;
                        });
                        return {
                            pages:
                                visible.length > 0 &&
                                visible.every((element) => {
                                    const canvas = element.querySelector<HTMLCanvasElement>('.page_canvas canvas');
                                    return (
                                        element.classList.contains('page_container--rendered') &&
                                        Boolean(
                                            canvas &&
                                            Math.abs(canvas.width - element.getBoundingClientRect().width * devicePixelRatio) <= 2 &&
                                            canvas.height > 0 &&
                                            canvas.checkVisibility(),
                                        ) &&
                                        !element.querySelector('.pdf-page-render-error')
                                    );
                                }),
                            thumbnails: [1, 2, 3, 4].every((number) => {
                                const canvas = document.querySelector<HTMLCanvasElement>(
                                    `.editor-pane.is-active [data-thumbnail-page="${number}"] .document-thumbnail-list__canvas-host canvas`,
                                );
                                return Boolean(canvas && canvas.width > 0 && canvas.height > 0 && canvas.checkVisibility());
                            }),
                        };
                    }),
                {timeout: 10_000},
            )
            .toEqual({
                pages: true,
                thumbnails: true,
            });
    });

    it('keeps the visible thumbnail triplet painted through sustained raster pressure', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-thumbnail-open-${Date.now()}`,
        });

        await session.page.setViewport({
            deviceScaleFactor: 2,
            // The three neighboring thumbnails are the regression subject.
            // Give their portrait canvases enough vertical CSS space to all
            // be genuinely viewport-resident instead of weakening the test
            // to include an intentionally cold offscreen neighbor.
            height: 1_600,
            width: 1_200,
        });
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-thumbnail-open-${Date.now()}.pdf`, 36);
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await ensureSidebarOpen(session.page);
        await openDocumentSidebarTab(session.page, 'Pages');
        await waitForFunctionInPage(
            session.page,
            () => {
                const pages = document.querySelector<HTMLElement>('.editor-pane.is-active .pdf-sidebar-pages');
                const firstCanvas = document.querySelector<HTMLCanvasElement>(
                    '.editor-pane.is-active [data-thumbnail-page="1"] .document-thumbnail-list__canvas-host canvas',
                );
                return Boolean(
                    pages && pages.getBoundingClientRect().height > 0 && firstCanvas && firstCanvas.width > 0 && firstCanvas.height > 0,
                );
            },
            {timeout: 10_000},
        );

        const pdfPageGeometry = await readBalancedScrollRegionGeometry(
            session,
            '.editor-pane.is-active #pdf-viewer',
            '.editor-pane.is-active #pdf-viewer .page_container[data-page="1"]',
        );
        expectDocumentScrollRegion(pdfPageGeometry, JSON.stringify({pdfPageGeometry}));
        const pdfThumbnailGeometry = await readBalancedScrollRegionGeometry(
            session,
            '.editor-pane.is-active .pdf-thumbnails',
            '.editor-pane.is-active [data-thumbnail-page="1"] .document-thumbnail-list__canvas-host canvas',
        );
        expectBalancedScrollRegion(pdfThumbnailGeometry, JSON.stringify({pdfThumbnailGeometry}));

        await goToPageViaToolbar(session.page, 18);
        await waitForFunctionInPage(
            session.page,
            () => Boolean(document.querySelector('.editor-pane.is-active [data-thumbnail-page="18"]')),
            {timeout: 10_000},
        );
        await requireWorkspaceCommand(session.page, 'setCustomZoomFromDisplay', [4]);
        await waitForWorkspaceToolbarSnapshot(session.page, {minEffectiveZoom: 3.99}, {timeoutMs: 15_000});

        await session.page.evaluate(() => {
            const probeWindow = window as IThumbnailPaintProbeWindow;
            const samples: IThumbnailPaintSample[] = [];
            const sampleCanvas = document.createElement('canvas');
            sampleCanvas.width = 32;
            sampleCanvas.height = 32;
            const sampleContext = sampleCanvas.getContext('2d', {willReadFrequently: true});
            let active = true;

            function sample() {
                if (!active) {
                    return;
                }
                const canvases = Array.from(
                    document.querySelectorAll<HTMLCanvasElement>(
                        '.editor-pane.is-active [data-pdf-thumbnail-drop-target] .document-thumbnail-list__canvas-host canvas',
                    ),
                );
                const container = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active [data-pdf-thumbnail-drop-target] .pdf-thumbnails',
                );
                const containerRect = container?.getBoundingClientRect() ?? null;
                for (const canvas of canvases) {
                    const item = canvas.closest<HTMLElement>('[data-thumbnail-page]');
                    const page = Number(item?.dataset.thumbnailPage);
                    if (!Number.isFinite(page) || page < 17 || page > 19) {
                        continue;
                    }
                    let contentPixels = 0;
                    if (sampleContext && canvas.width > 0 && canvas.height > 0) {
                        sampleContext.clearRect(0, 0, 32, 32);
                        sampleContext.drawImage(canvas, 0, 0, 32, 32);
                        const pixels = sampleContext.getImageData(0, 0, 32, 32).data;
                        for (let index = 0; index < pixels.length; index += 4) {
                            const alpha = pixels[index + 3] ?? 0;
                            if (alpha > 32) {
                                contentPixels += 1;
                            }
                        }
                    }
                    samples.push({
                        containerClientHeight: container?.clientHeight ?? 0,
                        containerScrollHeight: container?.scrollHeight ?? 0,
                        containerScrollTop: container?.scrollTop ?? 0,
                        contentPixels,
                        height: canvas.height,
                        intersectsViewport: Boolean(
                            item &&
                            containerRect &&
                            item.getBoundingClientRect().bottom > containerRect.top &&
                            item.getBoundingClientRect().top < containerRect.bottom,
                        ),
                        itemViewportTop: item && containerRect ? item.getBoundingClientRect().top - containerRect.top : 0,
                        page,
                        rendered: true,
                        timeMs: Math.round(performance.now()),
                        width: canvas.width,
                    });
                }
                requestAnimationFrame(sample);
            }

            probeWindow.__thumbnailPaintProbe = {
                samples,
                stop() {
                    active = false;
                },
            };
            requestAnimationFrame(sample);
        });

        // Centering is setup, not rail behavior. When the triplet has already
        // painted before this write, the stability window must still start
        // after it, or the test measures its own scroll as rail movement.
        const centeredAtMs = await session.page.evaluate(() => {
            const container = document.querySelector<HTMLElement>(
                '.editor-pane.is-active [data-pdf-thumbnail-drop-target] .pdf-thumbnails',
            );
            const current = document.querySelector<HTMLElement>('.editor-pane.is-active [data-thumbnail-page="18"]');
            if (!container || !current) {
                return performance.now();
            }
            const containerRect = container.getBoundingClientRect();
            const currentRect = current.getBoundingClientRect();
            container.scrollTop = Math.max(
                0,
                container.scrollTop + currentRect.top - containerRect.top - (container.clientHeight - currentRect.height) / 2,
            );
            container.dispatchEvent(new Event('scroll', {bubbles: true}));
            return performance.now();
        });
        let thumbnailTriplet: Array<{
            height: number;
            intersectsViewport: boolean;
            page: number;
            rendered: boolean;
            width: number;
        }> = [];
        const thumbnailDeadline = Date.now() + 20_000;
        while (Date.now() < thumbnailDeadline) {
            thumbnailTriplet = await session.page.evaluate(() =>
                [17, 18, 19].map((page) => {
                    const container = document.querySelector<HTMLElement>(
                        '.editor-pane.is-active [data-pdf-thumbnail-drop-target] .pdf-thumbnails',
                    );
                    const canvas = document.querySelector<HTMLCanvasElement>(
                        `.editor-pane.is-active [data-thumbnail-page="${String(page)}"] .document-thumbnail-list__canvas-host canvas`,
                    );
                    const item = canvas?.closest<HTMLElement>('[data-thumbnail-page]');
                    const containerRect = container?.getBoundingClientRect() ?? null;
                    const itemRect = item?.getBoundingClientRect() ?? null;
                    return {
                        height: canvas?.height ?? 0,
                        intersectsViewport: Boolean(
                            containerRect && itemRect && itemRect.bottom > containerRect.top && itemRect.top < containerRect.bottom,
                        ),
                        page,
                        rendered: Boolean(canvas),
                        width: canvas?.width ?? 0,
                    };
                }),
            );
            if (thumbnailTriplet.every((sample) => sample.intersectsViewport && sample.rendered && sample.width > 0 && sample.height > 0)) {
                break;
            }
            await session.page.evaluate(async () => {
                await new Promise((resolve) => setTimeout(resolve, 100));
            });
        }
        expect(
            thumbnailTriplet.every((sample) => sample.intersectsViewport && sample.rendered && sample.width > 0 && sample.height > 0),
            JSON.stringify(thumbnailTriplet),
        ).toBe(true);
        const pressureResult = await session.page.evaluate(async () => {
            const probeWindow = window as IThumbnailPaintProbeWindow;
            const applyPressure = () => probeWindow.__setWorkspaceSurfacePressureForE2E?.('critical');
            if (!probeWindow.__setWorkspaceSurfacePressureForE2E) {
                throw new Error('Workspace surface pressure E2E hook is unavailable');
            }
            applyPressure();
            const pressureTimer = window.setInterval(applyPressure, 200);
            try {
                await new Promise((resolve) => setTimeout(resolve, 5_500));
                window.clearInterval(pressureTimer);
                applyPressure();
                const snapshot = probeWindow.__getWorkspaceSurfaceBudgetForE2E?.() ?? null;
                return {snapshot};
            } finally {
                window.clearInterval(pressureTimer);
                probeWindow.__setWorkspaceSurfacePressureForE2E('none');
            }
        });
        const pressureSnapshot = pressureResult.snapshot;
        const samples = await session.page.evaluate(() => {
            const probe = (window as IThumbnailPaintProbeWindow).__thumbnailPaintProbe;
            probe?.stop();
            return probe?.samples ?? [];
        });

        const samplesByPage = Map.groupBy(samples, (sample) => sample.page);
        const regressions = Array.from(samplesByPage.entries()).flatMap(([page, pageSamples]) => {
            const firstPaintIndex = pageSamples.findIndex((sample) => sample.rendered && sample.contentPixels > 1);
            if (firstPaintIndex < 0) {
                return [];
            }
            const firstPaint = pageSamples[firstPaintIndex]!;
            const cleared = pageSamples
                .slice(firstPaintIndex + 1)
                .find((sample) => sample.width === 0 || sample.height === 0 || sample.contentPixels === 0);
            return cleared
                ? [
                      {
                          page,
                          firstPaint,
                          cleared,
                      },
                  ]
                : [];
        });
        const settledPages = Array.from(samplesByPage.entries())
            .filter(([, pageSamples]) => pageSamples.some((sample) => sample.rendered && sample.contentPixels > 1))
            .map(([page]) => page);
        const targetPages = [17, 18, 19];
        const stableStartTime = Math.max(
            centeredAtMs,
            ...targetPages.map(
                (page) => samplesByPage.get(page)?.find((sample) => sample.rendered && sample.contentPixels > 1)?.timeMs ?? 0,
            ),
        );
        const visibleCurrentPageSamples = samples.filter(
            (sample) => sample.page === 18 && sample.intersectsViewport && sample.timeMs >= stableStartTime,
        );
        const metricSpread = (values: number[]) => Math.max(...values) - Math.min(...values);

        expect(pressureSnapshot).toMatchObject({pressureLevel: 'critical'});
        expect(settledPages).toEqual(expect.arrayContaining(targetPages));
        expect(
            regressions,
            JSON.stringify({
                regressions,
                settledPages,
                pressureSnapshot,
            }),
        ).toEqual([]);
        for (const page of targetPages) {
            const finalSample = samplesByPage.get(page)?.at(-1);
            expect(finalSample, `missing final sample for thumbnail ${String(page)}`).toMatchObject({
                rendered: true,
                intersectsViewport: true,
            });
            expect(finalSample?.width ?? 0).toBeGreaterThan(0);
            expect(finalSample?.height ?? 0).toBeGreaterThan(0);
            expect(finalSample?.contentPixels ?? 0).toBeGreaterThan(1);
        }
        expect(visibleCurrentPageSamples.length).toBeGreaterThan(1);
        expect(metricSpread(visibleCurrentPageSamples.map((sample) => sample.containerScrollHeight))).toBeLessThanOrEqual(1);
        expect(metricSpread(visibleCurrentPageSamples.map((sample) => sample.containerScrollTop))).toBeLessThanOrEqual(1);
        expect(metricSpread(visibleCurrentPageSamples.map((sample) => sample.itemViewportTop))).toBeLessThanOrEqual(1);
    }, 120_000);

    it('keeps rapidly scrolled large-scan pages and thumbnails visibly occupied', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-thumbnail-fast-scroll-${Date.now()}`,
        });

        await session.page.setViewport({
            deviceScaleFactor: 2,
            height: 900,
            width: 1_400,
        });
        const fixturePath =
            process.env.EVB_E2E_THUMBNAIL_STRESS_PDF ??
            (await createLargeScannedFixturePdf(`viewer-thumbnail-fast-scroll-${Date.now()}.pdf`, 348, 0));
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);

        const viewerPoint = await session.page.evaluate(() => {
            const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host #pdf-viewer');
            if (!viewer) {
                throw new Error('PDF viewer was not found');
            }
            const rect = viewer.getBoundingClientRect();
            return {
                x: rect.left + rect.width / 2,
                y: rect.top + rect.height / 2,
            };
        });
        // Establish genuine viewport ownership before applying the deliberately
        // synthetic stress pattern below. A DOM-dispatched scroll is not user
        // intent and must not supersede a still-settling navigation anchor.
        await session.page.evaluate(() => {
            const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host #pdf-viewer');
            if (!viewer) {
                throw new Error('PDF viewer was not found');
            }
            document.documentElement.dataset.evbRapidScrollTrustedWheel = 'pending';
            viewer.addEventListener(
                'wheel',
                (event) => {
                    document.documentElement.dataset.evbRapidScrollTrustedWheel = event.isTrusted ? 'received' : 'untrusted';
                },
                {
                    capture: true,
                    once: true,
                },
            );
        });
        await session.page.mouse.move(viewerPoint.x, viewerPoint.y);
        await session.page.mouse.wheel({deltaY: 240});
        await waitForFunctionInPage(session.page, () => document.documentElement.dataset.evbRapidScrollTrustedWheel === 'received');

        const pageContinuity = await session.page.evaluate(async () => {
            const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host #pdf-viewer');
            if (!viewer) {
                throw new Error('PDF viewer was not found');
            }

            const sample = () => {
                const viewerRect = viewer.getBoundingClientRect();
                const mountedPages = Array.from(viewer.querySelectorAll<HTMLElement>('.page_container[data-page]'));
                const visiblePages = mountedPages.filter((page) => {
                    const rect = page.getBoundingClientRect();
                    return rect.bottom > viewerRect.top && rect.top < viewerRect.bottom;
                });
                const occupied = visiblePages.some((page) => {
                    const canvas = Array.from(page.querySelectorAll<HTMLCanvasElement>('.page_canvas__render-layer canvas')).find(
                        (candidate) => candidate.width > 0 && candidate.height > 0,
                    );
                    const skeleton = page.querySelector<HTMLElement>('.document-page-skeleton');
                    const skeletonRect = skeleton?.getBoundingClientRect() ?? null;
                    return Boolean(
                        canvas ||
                        (skeleton &&
                            getComputedStyle(skeleton).display !== 'none' &&
                            (skeletonRect?.width ?? 0) > 0 &&
                            (skeletonRect?.height ?? 0) > 0),
                    );
                });
                return {
                    firstMountedPage: Number(mountedPages[0]?.dataset.page ?? 0),
                    firstMountedTop: Math.round(mountedPages[0]?.getBoundingClientRect().top ?? 0),
                    lastMountedBottom: Math.round(mountedPages.at(-1)?.getBoundingClientRect().bottom ?? 0),
                    lastMountedPage: Number(mountedPages.at(-1)?.dataset.page ?? 0),
                    occupied,
                    scrollHeight: viewer.scrollHeight,
                    scrollTop: Math.round(viewer.scrollTop),
                    visiblePageCount: visiblePages.length,
                };
            };

            let consecutiveBlankFrames = 0;
            let maxConsecutiveBlankFrames = 0;
            let zeroVisiblePageFrames = 0;
            const motionSamples: Array<{
                firstMountedPage: number;
                firstMountedTop: number;
                lastMountedBottom: number;
                lastMountedPage: number;
                occupied: boolean;
                scrollHeight: number;
                scrollTop: number;
                visiblePageCount: number;
            }> = [];
            const maxScrollTop = Math.max(0, viewer.scrollHeight - viewer.clientHeight);
            for (let frame = 0; frame < 90; frame += 1) {
                const target = frame < 45 ? 0.5 + 0.46 * Math.sin(frame * 0.82) : 0.92 - 0.3 * (1 - (frame - 45) / 44) ** 3;
                viewer.scrollTop = maxScrollTop * target;
                viewer.dispatchEvent(new Event('scroll', {bubbles: true}));
                await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
                const frameSample = sample();
                motionSamples.push(frameSample);
                if (frameSample.visiblePageCount === 0) {
                    zeroVisiblePageFrames += 1;
                }
                if (frameSample.occupied) {
                    consecutiveBlankFrames = 0;
                } else {
                    consecutiveBlankFrames += 1;
                    maxConsecutiveBlankFrames = Math.max(maxConsecutiveBlankFrames, consecutiveBlankFrames);
                }
            }

            const finalScrollAt = performance.now();
            let finalSample = sample();
            while (!finalSample.occupied && performance.now() - finalScrollAt < 2_000) {
                await new Promise((resolve) => setTimeout(resolve, 25));
                finalSample = sample();
            }
            return {
                finalOccupiedElapsedMs: Math.round(performance.now() - finalScrollAt),
                finalSample,
                lastMotionSample: motionSamples.at(-1) ?? null,
                maxConsecutiveBlankFrames,
                zeroVisiblePageFrames,
            };
        });
        expect(pageContinuity.maxConsecutiveBlankFrames, JSON.stringify(pageContinuity)).toBeLessThanOrEqual(4);
        expect(pageContinuity.finalSample.occupied, JSON.stringify(pageContinuity)).toBe(true);
        expectWithinTimingBudget(pageContinuity.finalOccupiedElapsedMs, 2_000, JSON.stringify(pageContinuity));

        await ensureSidebarOpen(session.page);
        await openDocumentSidebarTab(session.page, 'Pages');
        await waitForFunctionInPage(
            session.page,
            () => Boolean(document.querySelector('.editor-pane.is-active .pdf-thumbnails .document-thumbnail-list__canvas-host canvas')),
            {timeout: 10_000},
        );

        const visualContinuity = await session.page.evaluate(async () => {
            const rail = document.querySelector<HTMLElement>('.editor-pane.is-active [data-pdf-thumbnail-drop-target] .pdf-thumbnails');
            if (!rail) {
                throw new Error('PDF thumbnail rail was not found');
            }

            const sampleVisibleItems = () => {
                const railRect = rail.getBoundingClientRect();
                return Array.from(rail.querySelectorAll<HTMLElement>('[data-thumbnail-page]')).flatMap((item) => {
                    const itemRect = item.getBoundingClientRect();
                    if (itemRect.bottom <= railRect.top || itemRect.top >= railRect.bottom) {
                        return [];
                    }
                    const canvas = item.querySelector<HTMLCanvasElement>('.document-thumbnail-list__canvas-host canvas');
                    const skeleton = item.querySelector<HTMLElement>('.document-thumbnail-list__placeholder');
                    let contentPixels = 0;
                    if (canvas && canvas.width > 0 && canvas.height > 0) {
                        const probe = document.createElement('canvas');
                        probe.width = 32;
                        probe.height = 32;
                        const context = probe.getContext('2d', {willReadFrequently: true});
                        if (context) {
                            context.drawImage(canvas, 0, 0, probe.width, probe.height);
                            const pixels = context.getImageData(0, 0, probe.width, probe.height).data;
                            for (let index = 0; index < pixels.length; index += 4) {
                                const red = pixels[index] ?? 255;
                                const green = pixels[index + 1] ?? 255;
                                const blue = pixels[index + 2] ?? 255;
                                const alpha = pixels[index + 3] ?? 0;
                                if (alpha > 0 && (red < 245 || green < 245 || blue < 245)) {
                                    contentPixels += 1;
                                }
                            }
                        }
                    }
                    const skeletonStyle = skeleton ? getComputedStyle(skeleton) : null;
                    const skeletonRect = skeleton?.getBoundingClientRect() ?? null;
                    const skeletonVisible = Boolean(
                        skeleton &&
                        skeletonStyle &&
                        skeletonStyle.display !== 'none' &&
                        skeletonStyle.visibility !== 'hidden' &&
                        Number.parseFloat(skeletonStyle.opacity || '1') > 0.01 &&
                        (skeletonRect?.width ?? 0) > 0 &&
                        (skeletonRect?.height ?? 0) > 0,
                    );
                    const canvasCommitted = Boolean(canvas);
                    const painted = canvasCommitted && contentPixels > 0;
                    return [
                        {
                            canvasCommitted,
                            contentPixels,
                            page: Number(item.dataset.thumbnailPage),
                            painted,
                            skeletonDisplay: skeletonStyle?.display ?? null,
                            skeletonHeight: skeletonRect?.height ?? 0,
                            skeletonOpacity: skeletonStyle?.opacity ?? null,
                            skeletonVisible,
                            skeletonWidth: skeletonRect?.width ?? 0,
                        },
                    ];
                });
            };

            const blankExposures: Array<{
                canvasCommitted: boolean;
                contentPixels: number;
                elapsedMs: number;
                page: number;
                skeletonDisplay: string | null;
                skeletonHeight: number;
                skeletonOpacity: string | null;
                skeletonVisible: boolean;
                skeletonWidth: number;
            }> = [];
            const startedAt = performance.now();
            let motionItemSamples = 0;
            const sampleFrame = () => {
                for (const item of sampleVisibleItems()) {
                    motionItemSamples += 1;
                    if (!item.canvasCommitted && !item.skeletonVisible) {
                        blankExposures.push({
                            canvasCommitted: item.canvasCommitted,
                            contentPixels: item.contentPixels,
                            elapsedMs: Math.round(performance.now() - startedAt),
                            page: item.page,
                            skeletonDisplay: item.skeletonDisplay,
                            skeletonHeight: item.skeletonHeight,
                            skeletonOpacity: item.skeletonOpacity,
                            skeletonVisible: item.skeletonVisible,
                            skeletonWidth: item.skeletonWidth,
                        });
                    }
                }
            };

            const maxScrollTop = Math.max(0, rail.scrollHeight - rail.clientHeight);
            for (let frame = 0; frame < 90; frame += 1) {
                const target = frame < 45 ? 0.5 + 0.44 * Math.sin(frame * 0.9) : 0.48 + 0.32 * (1 - (frame - 45) / 44) ** 3;
                rail.scrollTop = maxScrollTop * target;
                rail.dispatchEvent(new Event('scroll', {bubbles: true}));
                await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
                sampleFrame();
            }

            const finalJumpAt = performance.now();
            const settleDeadline = performance.now() + 10_000;
            let settledItems = sampleVisibleItems();
            let firstPaintElapsedMs: number | null = settledItems.some((item) => item.painted) ? 0 : null;
            while (performance.now() < settleDeadline && (settledItems.length === 0 || settledItems.some((item) => !item.painted))) {
                sampleFrame();
                await new Promise((resolve) => setTimeout(resolve, 50));
                settledItems = sampleVisibleItems();
                if (firstPaintElapsedMs === null && settledItems.some((item) => item.painted)) {
                    firstPaintElapsedMs = Math.round(performance.now() - finalJumpAt);
                }
            }
            return {
                blankExposures,
                firstPaintElapsedMs,
                motionItemSamples,
                settledElapsedMs: Math.round(performance.now() - finalJumpAt),
                settledItems,
            };
        });

        expect(visualContinuity.blankExposures).toEqual([]);
        expect(visualContinuity.motionItemSamples).toBeGreaterThan(0);
        expect(visualContinuity.firstPaintElapsedMs).not.toBeNull();
        expectWithinTimingBudget(visualContinuity.firstPaintElapsedMs, 2_000, 'thumbnail first paint');
        expectWithinTimingBudget(visualContinuity.settledElapsedMs, 5_000, 'thumbnail settle');
        expect(visualContinuity.settledItems.length).toBeGreaterThan(0);
        expect(
            visualContinuity.settledItems.every((item) => item.painted),
            JSON.stringify(visualContinuity.settledItems),
        ).toBe(true);
    }, 120_000);

    it('opens a PNG image through the same document entrypoint', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            extraEnv: {
                EVB_PDF_IMAGE_COMBINE_ENABLE: '1',
                EVB_PDF_NATIVE_ASSEMBLER_ENABLE: '1',
            },
            sessionName: () => `e2e-viewer-smoke-image-${Date.now()}`,
        });

        const pngPath = createPngFixture(`viewer-smoke-image-${Date.now()}.png`);
        await triggerOpenPathInApp(session.page, pngPath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);

        const snapshot = await waitForViewerSmokeSnapshot(session, {
            viewerHeight: 300,
            firstPageHeight: 0,
        });
        expect(snapshot.hostHeight).toBeGreaterThan(300);
        expect(snapshot.viewerHeight).toBeGreaterThan(300);
        expect(snapshot.visiblePages).toEqual([1]);
        expect(snapshot.firstPageWidth).toBeGreaterThan(0);
        expect(snapshot.firstPageHeight).toBeGreaterThan(0);
        expect(snapshot.firstPagePainted).toBe(true);
    });
});

// Each case restarts the app with a test-mode destination for a native save or
// print dialog, so these run under their own session instead of the shared one.
describe('Electron E2E - Document Output', () => {
    const sessionFixture = createElectronE2ESessionFixture({sessionName: () => `e2e-document-output-${Date.now()}`});

    const rasterizer = resolve(
        process.cwd(),
        'resources',
        'poppler',
        resolvePlatformArchTag(),
        'bin',
        process.platform === 'win32' ? 'pdftoppm.exe' : 'pdftoppm',
    );
    function rasterizePrint(pdfPath: string, prefix: string) {
        return execFileAsync(rasterizer, ['-r', '72', '-png', pdfPath, prefix]);
    }

    async function printFixture(fixturePath: string, printedPath: string, orientation: 'auto' | 'portrait') {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-document-print-${Date.now()}`,
            extraEnv: {
                EVB_PRINT_DIALOG_TEST_MODE: 'print-to-pdf',
                EVB_PRINT_DIALOG_TEST_OUTPUT_PATH: printedPath,
            },
        });
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForViewerInteractive(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await clickVisibleToolbarButton(session.page, 'Print');
        if (orientation === 'portrait') {
            const portrait = await session.page.waitForSelector('::-p-xpath(//*[@role="dialog"]//button[normalize-space(.)="Portrait"])', {
                visible: true,
            });
            await clickAsUser(session.page, portrait!);
        }
        const submit = await session.page.waitForSelector(
            '::-p-xpath(//*[@role="dialog"]//button[normalize-space(.)="Print..."][not(@disabled)])',
            {visible: true},
        );
        await clickAsUser(session.page, submit!);
        await expect.poll(() => existsSync(printedPath), {timeout: 30_000}).toBe(true);
        return session;
    }

    it('prints appearance-less annotation styles through advanced print', async () => {
        const printDirectory = resolve(process.cwd(), '.devkit', 'tmp', `annotation-print-${Date.now()}`);
        await mkdir(printDirectory, {recursive: true});
        const fixturePath = join(printDirectory, 'annotations.pdf');
        const printedPath = join(printDirectory, 'printed.pdf');
        const expectedPath = join(printDirectory, 'native.pdf');
        onTestFinished(() =>
            rm(printDirectory, {
                force: true,
                recursive: true,
            }),
        );
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const styles = ['S', 'D', 'B', 'I', 'U', 'Mystery'];
        const line = {
            Subtype: 'Line',
            L: [120, 550, 280, 650],
        };
        const inset = [30, 30, 30, 30];
        const vertices = [120, 520, 200, 680, 280, 520];
        const controls = styles.map((style) => ({
            Subtype: 'Square',
            BS: {
                W: 4,
                S: style,
                D: new Array<number>(),
            },
        }));
        controls.push({
            Subtype: 'Square',
            BS: {
                W: 4,
                S: 'D',
                D: [-1, 2],
            },
        });
        const printAnnotations = [
            ...controls,
            {
                Subtype: 'Square',
                Border: [0, 0, 4, []],
            },
            {
                Subtype: 'Square',
                BS: {
                    W: 4,
                    S: 'D',
                    D: [0, 0],
                },
            },
            ...[0, 1, 2].map((intensity) => ({
                Subtype: 'Circle',
                BE: {
                    S: 'C',
                    I: intensity,
                },
                RD: inset,
            })),
            {
                Subtype: 'Square',
                RD: inset,
            },
            ...['Square', 'Circle', 'Diamond', 'OpenArrow', 'ClosedArrow', 'None', 'Butt', 'ROpenArrow', 'RClosedArrow', 'Slash'].map(
                (ending) => ({
                    ...line,
                    LE: [ending, ending],
                    BS: {
                        W: 4,
                        S: 'D',
                        D: [8, 8],
                    },
                }),
            ),
            {
                Subtype: 'PolyLine',
                Vertices: [120, 520, 120, 680, 280, 680],
                LE: ['OpenArrow', 'OpenArrow'],
            },
            ...[[], [0, 0, 1]].map((interior) => ({
                ...line,
                LE: ['ClosedArrow', 'ClosedArrow'],
                IC: interior,
            })),
            {
                Subtype: 'Polygon',
                Vertices: vertices,
            },
            {
                Subtype: 'Ink',
                InkList: [vertices],
            },
            ...styles.map((style) => ({
                Subtype: 'FreeText',
                Contents: PDFString.of('Printable text'),
                DA: PDFString.of('/Helv 12 Tf 0 g'),
                BS: {
                    W: 4,
                    S: style,
                },
                RD: [10, 10, 10, 10],
            })),
            {
                Subtype: 'FreeText',
                Contents: PDFHexString.fromText('Latin abc ܐ xyz'),
                DA: PDFString.of('/Missing 20 Tf 0 g'),
                BS: {W: 0},
                C: [],
            },
            {
                Subtype: 'FreeText',
                Contents: PDFString.of('Rotate ABC'),
                DA: PDFString.of('/Missing 20 Tf 0 g'),
                BS: {W: 0},
                C: [],
                PageRotation: 90,
            },
        ];
        for (const annotation of printAnnotations) {
            const page = pdf.addPage([595.28, 841.89]);
            if ('PageRotation' in annotation) {
                page.node.set(PDFName.of('Rotate'), pdf.context.obj(annotation.PageRotation));
            }
            page.node.set(PDFName.of('Resources'), pdf.context.obj({Font: {Helv: font.ref}}));
            const reference = pdf.context.register(
                pdf.context.obj({
                    Type: 'Annot',
                    Rect: [90, 490, 310, 710],
                    C: [1, 0, 0],
                    F: 4,
                    BS: {W: 4},
                    ...annotation,
                }),
            );
            page.node.set(PDFName.of('Annots'), pdf.context.obj([reference]));
        }
        await writeFile(fixturePath, await pdf.save({useObjectStreams: false}));
        const evidenceDirectory = process.env.EVB_AU66BR5_EVIDENCE_DIR;
        if (evidenceDirectory) {
            await mkdir(evidenceDirectory, {recursive: true});
            await copyFile(fixturePath, join(evidenceDirectory, 'annotations.pdf'));
        }
        const session = await printFixture(fixturePath, printedPath, 'portrait');
        if (evidenceDirectory) {
            onTestFinished(async () => {
                await sessionFixture.stop({preserveArtifacts: true});
                await cp(join(process.cwd(), '.devkit', 'sessions', session.name, 'recordings'), join(evidenceDirectory, 'recordings'), {
                    recursive: true,
                });
                // Keep this suite's normal session owner ready for later cases.
                await sessionFixture.start({clean: true});
            });
        }
        const {resolveNativePageOpsPath} = await import('@electron/features/page-ops/public/nativePageOpsPath');
        const {runNativeToolCommand} = await import('@electron/native-tools/runNativeToolCommand');
        await runNativeToolCommand(resolveNativePageOpsPath()!, [
            'print-layout',
            '--input',
            fixturePath,
            '--output',
            expectedPath,
            '--view-mode',
            'single',
            '--orientation',
            'portrait',
        ]);
        expect((await PDFDocument.load(await readFile(printedPath))).getPageCount()).toBe(printAnnotations.length);
        await rasterizePrint(printedPath, join(printDirectory, 'app'));
        await rasterizePrint(expectedPath, join(printDirectory, 'native'));
        for (const name of (await readdir(printDirectory)).filter((name) => name.startsWith('app-') && name.endsWith('.png'))) {
            expect(await readFile(join(printDirectory, name))).toEqual(
                await readFile(join(printDirectory, name.replace('app-', 'native-'))),
            );
        }
        if (evidenceDirectory) {
            await copyFile(printedPath, join(evidenceDirectory, 'printed.pdf'));
            await copyFile(expectedPath, join(evidenceDirectory, 'native.pdf'));
            await session.page.screenshot({path: join(evidenceDirectory, 'completed.png')});
        }
        for (const pageNumber of [printAnnotations.length - 1, printAnnotations.length]) {
            const image = decodePng(await readFile(join(printDirectory, `app-${pageNumber}.png`)));
            let ink = 0;
            for (let i = 0; i < image.data.length; i += image.channels) {
                if (Math.min(Number(image.data[i]), Number(image.data[i + 1]), Number(image.data[i + 2])) < 220) {
                    ink += 1;
                }
            }
            if (evidenceDirectory) {
                await copyFile(join(printDirectory, `app-${pageNumber}.png`), join(evidenceDirectory, `printed-page-${pageNumber}.png`));
            }
            console.info(`[FreeText print] page=${pageNumber} ink=${ink}`);
            expect.soft(ink, `FreeText page ${pageNumber} must print its text`).toBeGreaterThan(300);
        }
    }, 180_000);

    it('prints Auto annotations on their own pages and preserves appearance-bearing PDF bytes', async () => {
        const fixtureDirectory = resolve(process.cwd(), 'tests/fixtures/electron/interop/print-semitic');
        const printDirectory = resolve(process.cwd(), '.devkit', 'tmp', `auto-print-${Date.now()}`);
        await mkdir(printDirectory, {recursive: true});
        onTestFinished(() =>
            rm(printDirectory, {
                force: true,
                recursive: true,
            }),
        );
        const printedPath = join(printDirectory, 'printed.pdf');
        const controlPath = join(printDirectory, 'control.pdf');
        const control = await PDFDocument.load(await readFile(resolve('tests/fixtures/electron/freetext-lifecycle-test.pdf')));
        for (const page of control.getPages()) {
            const annotations = page.node.Annots()?.asArray() ?? [];
            page.node.set(
                PDFName.of('Annots'),
                control.context.obj(annotations.filter((reference) => control.context.lookup(reference, PDFDict).has(PDFName.of('AP')))),
            );
        }
        await writeFile(controlPath, await control.save());
        const semiticPath = join(fixtureDirectory, 'semitic.pdf');
        // Odd sizes and turns where only page 2's Square lacks an appearance.
        const mixedPath = join(printDirectory, 'mixed.pdf');
        const mixed = await PDFDocument.create();
        for (const [index, size] of (
            [
                [306, 396],
                [1000, 250],
                [500, 700],
                [612, 792],
            ] as const
        ).entries()) {
            const page = mixed.addPage([...size]);
            page.node.set(PDFName.of('Rotate'), mixed.context.obj(index * 90));
            page.drawRectangle({
                x: 20,
                y: 30,
                width: 180,
                height: 60,
                color: rgb(0.3, 0.6, 0.7),
            });
            const appearance = mixed.context.register(
                mixed.context.flateStream('q 1 0 0 RG 2 w 1 1 118 58 re S Q', {
                    Type: 'XObject',
                    Subtype: 'Form',
                    BBox: [0, 0, 120, 60],
                }),
            );
            page.node.set(
                PDFName.of('Annots'),
                mixed.context.obj([
                    mixed.context.register(
                        mixed.context.obj({
                            Type: 'Annot',
                            Subtype: 'Square',
                            Rect: [30, 120, 150, 180],
                            F: 4,
                            C: [1, 0, 0],
                            BS: {W: 2},
                            ...(index === 1 ? {} : {AP: {N: appearance}}),
                        }),
                    ),
                ]),
            );
        }
        await writeFile(mixedPath, await mixed.save({useObjectStreams: false}));
        // FreeText drawn only by its embedded Devanagari font, in an image-heavy
        // file whose dictionaries load structurally. The native layout of a small
        // copy, which loads eagerly, is the expected drawing.
        const devanagariFont = await readFile(resolve('tests/fixtures/electron/interop/print-devanagari/NotoSansDevanagari-subset.ttf'));
        const writeDevanagariPdf = async (path: string, imageBytes: number) => {
            const pdf = await PDFDocument.create();
            const page = pdf.addPage([612, 792]);
            const program = pdf.context.register(pdf.context.stream(devanagariFont, {Length1: devanagariFont.length}));
            const descriptor = pdf.context.register(
                pdf.context.obj({
                    Type: 'FontDescriptor',
                    FontName: 'NotoSansDevanagari',
                    FontFile2: program,
                    Flags: 32,
                    FontBBox: [-1000, -1000, 2000, 2000],
                    ItalicAngle: 0,
                    Ascent: 1000,
                    Descent: -500,
                    CapHeight: 900,
                    StemV: 80,
                }),
            );
            const descendant = pdf.context.register(
                pdf.context.obj({
                    Type: 'Font',
                    Subtype: 'CIDFontType2',
                    BaseFont: 'NotoSansDevanagari',
                    CIDSystemInfo: {
                        Registry: PDFString.of('Adobe'),
                        Ordering: PDFString.of('Identity'),
                        Supplement: 0,
                    },
                    FontDescriptor: descriptor,
                    CIDToGIDMap: 'Identity',
                }),
            );
            const font = pdf.context.register(
                pdf.context.obj({
                    Type: 'Font',
                    Subtype: 'Type0',
                    BaseFont: 'NotoSansDevanagari',
                    Encoding: 'Identity-H',
                    DescendantFonts: [descendant],
                }),
            );
            const image = pdf.context.register(
                pdf.context.stream(new Uint8Array(imageBytes), {
                    Type: 'XObject',
                    Subtype: 'Image',
                    Width: 1,
                    Height: 1,
                    ColorSpace: 'DeviceGray',
                    BitsPerComponent: 8,
                }),
            );
            page.node.set(
                PDFName.of('Resources'),
                pdf.context.obj({
                    Font: {DocFont: font},
                    XObject: {Im: image},
                }),
            );
            page.node.set(
                PDFName.of('Annots'),
                pdf.context.obj([
                    pdf.context.register(
                        pdf.context.obj({
                            Type: 'Annot',
                            Subtype: 'FreeText',
                            Rect: [60, 120, 550, 220],
                            F: 4,
                            Contents: PDFHexString.fromText('हिन्दी नमस्ते'),
                            DA: PDFString.of('/DocFont 28 Tf 0 g'),
                            BS: {W: 0},
                            P: page.ref,
                        }),
                    ),
                ]),
            );
            await writeFile(path, await pdf.save({useObjectStreams: false}));
        };
        const devanagariPath = join(printDirectory, 'devanagari.pdf');
        const devanagariExpectedPath = join(printDirectory, 'devanagari-expected.pdf');
        await writeDevanagariPdf(devanagariPath, 18 * 1024 * 1024);
        await writeDevanagariPdf(join(printDirectory, 'devanagari-small.pdf'), 1);
        const {resolveNativePageOpsPath} = await import('@electron/features/page-ops/public/nativePageOpsPath');
        const {runNativeToolCommand} = await import('@electron/native-tools/runNativeToolCommand');
        await runNativeToolCommand(resolveNativePageOpsPath()!, [
            'print-layout',
            '--input',
            join(printDirectory, 'devanagari-small.pdf'),
            '--output',
            devanagariExpectedPath,
            '--view-mode',
            'single',
            '--orientation',
            'auto',
        ]);
        // A page without a MediaBox anywhere, which readers take as Letter.
        const noMediaBoxPath = join(printDirectory, 'no-media-box.pdf');
        const noMediaBox = await PDFDocument.create();
        const noMediaBoxPage = noMediaBox.addPage([612, 792]);
        noMediaBoxPage.node.delete(PDFName.of('MediaBox'));
        noMediaBoxPage.node.set(
            PDFName.of('Annots'),
            noMediaBox.context.obj([
                noMediaBox.context.register(
                    noMediaBox.context.obj({
                        Type: 'Annot',
                        Subtype: 'FreeText',
                        Rect: [60, 600, 400, 700],
                        F: 4,
                        Contents: PDFString.of('Margin note'),
                        DA: PDFString.of('/Helv 18 Tf 0 0 1 rg'),
                    }),
                ),
            ]),
        );
        await writeFile(noMediaBoxPath, await noMediaBox.save({useObjectStreams: false}));
        // Inside the note's rectangle and clear of any border, only its text paints.
        const marginNoteText = [64, 604, 396, 696];
        // A filled form that relies on NeedAppearances, beside a FreeText without /AP.
        const formPath = join(printDirectory, 'form.pdf');
        const form = await PDFDocument.create();
        const formPage = form.addPage([612, 792]);
        const fieldRect = [72, 600, 300, 630];
        const noteRect = [72, 400, 300, 460];
        const field = form.context.register(
            form.context.obj({
                Type: 'Annot',
                Subtype: 'Widget',
                FT: 'Tx',
                T: PDFString.of('name'),
                V: PDFString.of('Field value'),
                DA: PDFString.of('/Helv 12 Tf 0 g'),
                Rect: fieldRect,
                F: 4,
                P: formPage.ref,
            }),
        );
        const note = form.context.register(
            form.context.obj({
                Type: 'Annot',
                Subtype: 'FreeText',
                Contents: PDFString.of('Printed note'),
                DA: PDFString.of('/Helv 14 Tf 0 0 1 rg'),
                Rect: noteRect,
                F: 4,
                P: formPage.ref,
            }),
        );
        formPage.node.set(PDFName.of('Annots'), form.context.obj([field, note]));
        const helvetica = form.context.register(
            form.context.obj({
                Type: 'Font',
                Subtype: 'Type1',
                BaseFont: 'Helvetica',
            }),
        );
        form.catalog.set(
            PDFName.of('AcroForm'),
            form.context.obj({
                Fields: [field],
                NeedAppearances: true,
                DR: {Font: {Helv: helvetica}},
                DA: PDFString.of('/Helv 0 Tf 0 g'),
            }),
        );
        await writeFile(
            formPath,
            await form.save({
                useObjectStreams: false,
                updateFieldAppearances: false,
            }),
        );
        // Rows of a 72 dpi render inside a PDF rectangle.
        const renderedRegion = async (png: string, rect: number[]) => {
            const [left = 0, bottom = 0, right = 0, top = 0] = rect;
            const image = decodePng(await readFile(png));
            const values: number[] = [];
            for (let y = image.height - top; y < image.height - bottom; y += 1) {
                values.push(...image.data.subarray((y * image.width + left) * image.channels, (y * image.width + right) * image.channels));
            }
            return values;
        };
        const geometry = async (bytes: Buffer) =>
            (await PDFDocument.load(bytes)).getPages().map((page) => [page.getWidth(), page.getHeight(), page.getRotation().angle]);
        const evidenceDirectory = process.env.EVB_PRINTAUTO_EVIDENCE_DIR;
        // The byte control runs first so a missing Semitic print still records it.
        for (const name of ['control', 'mixed', 'form', 'devanagari', 'semitic', 'portrait', 'noMediaBox'] as const) {
            const source = {
                control: controlPath,
                mixed: mixedPath,
                form: formPath,
                devanagari: devanagariPath,
                semitic: semiticPath,
                portrait: semiticPath,
                noMediaBox: noMediaBoxPath,
            }[name];
            await rm(printedPath, {force: true});
            const session = await printFixture(source, printedPath, name === 'portrait' ? 'portrait' : 'auto');
            if (evidenceDirectory) {
                await mkdir(evidenceDirectory, {recursive: true});
                await copyFile(source, join(evidenceDirectory, `${name}-source.pdf`));
                await copyFile(printedPath, join(evidenceDirectory, `${name}-printed.pdf`));
            }
            if (name === 'control') {
                expect.soft(await readFile(printedPath)).toEqual(await readFile(source));
                console.info('[Auto print] appearance control byte comparison complete');
                continue;
            }
            if (name === 'mixed') {
                const sourceBytes = await readFile(source);
                const printed = await readFile(printedPath);
                expect.soft(await geometry(printed), 'Auto keeps every page size and turn').toEqual(await geometry(sourceBytes));
                expect.soft(printed.subarray(0, sourceBytes.length)).toEqual(sourceBytes);
                const square = (await PDFDocument.load(printed)).getPage(1).node.Annots()?.lookup(0, PDFDict);
                expect.soft(square?.has(PDFName.of('AP')), 'page 2 Square gains its appearance').toBe(true);
                continue;
            }
            if (name === 'noMediaBox') {
                await rasterizePrint(printedPath, join(printDirectory, 'no-media-box-printed'));
                const printedPage = decodePng(await readFile(join(printDirectory, 'no-media-box-printed-1.png')));
                expect.soft([printedPage.width, printedPage.height], 'the page renders as Letter').toEqual([612, 792]);
                const noteText = await renderedRegion(join(printDirectory, 'no-media-box-printed-1.png'), marginNoteText);
                expect
                    .soft(
                        noteText.some((value) => value < 128),
                        'the note prints its text',
                    )
                    .toBe(true);
                continue;
            }
            if (name === 'devanagari') {
                await rasterizePrint(printedPath, join(printDirectory, 'devanagari-printed'));
                await rasterizePrint(devanagariExpectedPath, join(printDirectory, 'devanagari-expected'));
                const pagePixels = async (png: string) =>
                    createHash('sha256')
                        .update(decodePng(await readFile(join(printDirectory, png))).data)
                        .digest('hex');
                expect.soft(await pagePixels('devanagari-printed-1.png')).toBe(await pagePixels('devanagari-expected-1.png'));
                continue;
            }
            if (name === 'form') {
                const sourceBytes = await readFile(source);
                const printed = await readFile(printedPath);
                expect.soft(printed.subarray(0, sourceBytes.length)).toEqual(sourceBytes);
                const annotations = (await PDFDocument.load(printed)).getPage(0).node.Annots();
                expect.soft(annotations?.lookup(0, PDFDict).has(PDFName.of('AP')), 'the field keeps printing from its value').toBe(false);
                expect.soft(annotations?.lookup(1, PDFDict).has(PDFName.of('AP')), 'the FreeText gains its appearance').toBe(true);
                // Base handed the source itself to the printer.
                await rasterizePrint(printedPath, join(printDirectory, 'form-printed'));
                await rasterizePrint(source, join(printDirectory, 'form-base'));
                expect
                    .soft(await renderedRegion(join(printDirectory, 'form-printed-1.png'), fieldRect), 'the field value prints as on base')
                    .toEqual(await renderedRegion(join(printDirectory, 'form-base-1.png'), fieldRect));
                const noteRegion = await renderedRegion(join(printDirectory, 'form-printed-1.png'), noteRect);
                expect
                    .soft(
                        noteRegion.some((value) => value < 128),
                        'the FreeText prints',
                    )
                    .toBe(true);
                continue;
            }
            await rasterizePrint(printedPath, join(printDirectory, 'printed'));
            await rasterizePrint(join(fixtureDirectory, 'reference.pdf'), join(printDirectory, 'reference'));
            if (evidenceDirectory) {
                await copyFile(join(printDirectory, 'printed-1.png'), join(evidenceDirectory, `${name}-printed.png`));
                await copyFile(join(printDirectory, 'reference-1.png'), join(evidenceDirectory, 'semitic-reference.png'));
                await session.page.screenshot({path: join(evidenceDirectory, `${name}-completed.png`)});
            }
            const pixelHash = (bytes: Buffer) => createHash('sha256').update(decodePng(bytes).data).digest('hex');
            expect(pixelHash(await readFile(join(printDirectory, 'printed-1.png')))).toBe(
                pixelHash(await readFile(join(printDirectory, 'reference-1.png'))),
            );
        }
    }, 180_000);

    it('hands off the first dirty path-backed print without saving the original', async () => {
        const fixturePath = await createLargeScannedFixturePdf(`viewer-smoke-dirty-print-${Date.now()}.pdf`, 1, 17 * 1024 * 1024);
        const sourceChecksum = createHash('sha256')
            .update(await readFile(fixturePath))
            .digest('hex');
        const printDirectory = resolve(process.cwd(), '.devkit', 'tmp', `viewer-smoke-dirty-print-${Date.now()}`);
        const printedPath = join(printDirectory, 'printed.pdf');
        await mkdir(printDirectory, {recursive: true});
        onTestFinished(() =>
            rm(printDirectory, {
                force: true,
                recursive: true,
            }),
        );
        // The existing native-dialog test mode retains the actual path handoff
        // artifact. It does not exercise a physical printer or its OS dialog.
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-smoke-dirty-print-${Date.now()}`,
            extraEnv: {
                EVB_PRINT_DIALOG_TEST_MODE: 'print-to-pdf',
                EVB_PRINT_DIALOG_TEST_OUTPUT_PATH: printedPath,
            },
        });
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForViewerInteractive(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        const marker = 'First dirty print contains accepted text';
        await createCanonicalTextBoxWithPointer(session.page, marker, {
            x: 0.4,
            y: 0.31,
        });
        await session.page.waitForSelector('.tab.is-dirty', {visible: true});
        await clickVisibleToolbarButton(session.page, 'Print');
        const submit = await session.page.waitForSelector(
            '::-p-xpath(//*[@role="dialog"]//button[normalize-space(.)="Print..."][not(@disabled)])',
            {
                timeout: 15_000,
                visible: true,
            },
        );
        await clickAsUser(session.page, submit!);
        await expect
            .poll(
                async () => {
                    if (!existsSync(printedPath)) {
                        return [];
                    }
                    return readPdfTextAnnotationRecords(printedPath);
                },
                {timeout: 30_000},
            )
            .toEqual(expect.arrayContaining([expect.objectContaining({contents: marker})]));
        expect(
            createHash('sha256')
                .update(await readFile(fixturePath))
                .digest('hex'),
        ).toBe(sourceChecksum);
        await session.page.waitForSelector('.tab.is-dirty', {visible: true});
    }, 120_000);

    it.each(['Save', 'Save As', 'Save then edit'] as const)('prints a text box after %s', async (scenario) => {
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-smoke-print-after-save-${Date.now()}.pdf`, 1);
        const printDirectory = resolve(process.cwd(), '.devkit', 'tmp', `viewer-smoke-print-after-save-${Date.now()}`);
        const printedPath = join(printDirectory, 'printed.pdf');
        await mkdir(printDirectory, {recursive: true});
        onTestFinished(() =>
            rm(printDirectory, {
                force: true,
                recursive: true,
            }),
        );
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-smoke-print-after-save-${Date.now()}`,
            extraEnv: {
                EVB_PRINT_DIALOG_TEST_MODE: 'print-to-pdf',
                EVB_PRINT_DIALOG_TEST_OUTPUT_PATH: printedPath,
                EVB_E2E_SAVE_DIALOG_PATH: join(printDirectory, 'saved-as.pdf'),
            },
        });
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForViewerInteractive(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        const marker = 'Printed after save contains accepted text';
        await createCanonicalTextBoxWithPointer(session.page, marker, {
            x: 0.4,
            y: 0.31,
        });
        await session.page.waitForSelector('.tab.is-dirty', {visible: true});
        if (scenario === 'Save As') {
            await activateMenuItemAsUser(session.page, {accelerator: 'CmdOrCtrl+Shift+S'});
        } else {
            await clickVisibleToolbarButton(session.page, 'Save');
        }
        await waitForFunctionInPage(session.page, () => !document.querySelector('.tab.is-dirty'), {timeout: VIEWER_SMOKE_OPEN_TIMEOUT_MS});
        const secondMarker = 'Second unsaved edit is printed too';
        if (scenario === 'Save then edit') {
            await createCanonicalTextBoxWithPointer(session.page, secondMarker, {
                x: 0.4,
                y: 0.45,
            });
            await session.page.waitForSelector('.tab.is-dirty', {visible: true});
        }
        await clickVisibleToolbarButton(session.page, 'Print');
        const submit = await session.page.waitForSelector(
            '::-p-xpath(//*[@role="dialog"]//button[normalize-space(.)="Print..."][not(@disabled)])',
            {
                timeout: 15_000,
                visible: true,
            },
        );
        await clickAsUser(session.page, submit!);
        // A refused print reports its reason in a failure toast and writes nothing,
        // so the toast's text is the failure to report.
        const deadline = Date.now() + 30_000;
        while (!existsSync(printedPath)) {
            const failure = await session.page.evaluate(() => document.querySelector('.app-toast-failure')?.textContent?.trim() ?? '');
            if (failure) {
                throw new Error(`Printing after Save failed: ${failure}`);
            }
            if (Date.now() > deadline) {
                throw new Error('Printing after Save wrote no file');
            }
            await delay(250);
        }
        // The printed page must show the saved text box, whichever route printed it.
        const printedText = async () => {
            const {stdout} = await execFileAsync(
                resolve(
                    process.cwd(),
                    'resources',
                    'poppler',
                    resolvePlatformArchTag(),
                    'bin',
                    process.platform === 'win32' ? 'pdftotext.exe' : 'pdftotext',
                ),
                [printedPath, '-'],
                {timeout: 30_000},
            );
            return stdout.replace(/\s+/gu, ' ');
        };
        await expect.poll(printedText, {timeout: 30_000}).toContain(marker);
        if (scenario === 'Save then edit') {
            expect(await printedText()).toContain(secondMarker);
            await session.page.waitForSelector('.tab.is-dirty', {visible: true});
        }
    });

    it('crpart3ne prints single Auto when the native layout tool is unavailable', async () => {
        const fixturePath = await createMultiPageTextFixturePdf(`crpart3ne-print-${Date.now()}.pdf`, 1);
        const printDirectory = resolve(process.cwd(), '.devkit', 'tmp', `crpart3ne-print-${Date.now()}`);
        const printedPath = join(printDirectory, 'printed.pdf');
        await mkdir(printDirectory, {recursive: true});
        onTestFinished(() =>
            rm(printDirectory, {
                force: true,
                recursive: true,
            }),
        );
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-crpart3ne-print-${Date.now()}`,
            extraEnv: {
                EVB_PRINT_DIALOG_TEST_MODE: 'print-to-pdf',
                EVB_PRINT_DIALOG_TEST_OUTPUT_PATH: printedPath,
            },
        });
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForViewerInteractive(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        const paths = [
            resolve('public', 'wasm', 'evb-pdf-page-ops.wasm'),
            resolve('nuxt-output', 'public', 'wasm', 'evb-pdf-page-ops.wasm'),
        ];
        const moved: string[] = [];
        try {
            for (const path of paths) {
                await rename(path, `${path}.crpart3ne-away`).then(
                    () => moved.push(path),
                    () => undefined,
                );
            }
            expect(moved.length).toBeGreaterThan(0);
            expect(
                (
                    await Promise.all(
                        paths.map((path) =>
                            stat(path).then(
                                () => true,
                                () => false,
                            ),
                        ),
                    )
                ).some(Boolean),
            ).toBe(false);
            await clickFoundAsUser(
                session.page,
                () =>
                    Array.from(document.querySelectorAll<HTMLButtonElement>('button[aria-label="Print"]')).find(
                        (button) => !button.disabled && button.checkVisibility(),
                    ),
                null,
                {description: 'Open print dialog'},
            );
            const submit = await session.page.waitForSelector(
                '::-p-xpath(//*[@role="dialog"]//button[normalize-space(.)="Print..."][not(@disabled)])',
                {
                    timeout: 15_000,
                    visible: true,
                },
            );
            await clickAsUser(session.page, submit!);
            await expect
                .poll(
                    async () => {
                        try {
                            return (await PDFDocument.load(await readFile(printedPath))).getPageCount();
                        } catch {
                            return null;
                        }
                    },
                    {timeout: 30_000},
                )
                .toBe(1);
            const {stdout} = await execFileAsync(
                resolve(
                    'resources',
                    'poppler',
                    resolvePlatformArchTag(),
                    'bin',
                    process.platform === 'win32' ? 'pdftotext.exe' : 'pdftotext',
                ),
                [printedPath, '-'],
            );
            expect(stdout).toContain('Page 1 sample text');
        } finally {
            for (const path of moved) {
                await rename(`${path}.crpart3ne-away`, path);
            }
        }
    }, 90_000);

    it('prints a typed page range of a PDF through the print dialog', async () => {
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-smoke-print-range-${Date.now()}.pdf`, 4);
        const printDirectory = resolve(process.cwd(), '.devkit', 'tmp', `viewer-smoke-print-range-${Date.now()}`);
        const printedPath = join(printDirectory, 'printed.pdf');
        await mkdir(printDirectory, {recursive: true});
        onTestFinished(() =>
            rm(printDirectory, {
                force: true,
                recursive: true,
            }),
        );
        // The system print dialog cannot be driven headlessly; this test mode
        // hands the job the dialog would receive to a file instead.
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-smoke-print-range-${Date.now()}`,
            extraEnv: {
                EVB_PRINT_DIALOG_TEST_MODE: 'print-to-pdf',
                EVB_PRINT_DIALOG_TEST_OUTPUT_PATH: printedPath,
            },
        });
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForViewerInteractive(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);

        // The toolbar keeps a hidden measuring copy of itself; press the one the user sees.
        await waitForFunctionInPage(
            session.page,
            () =>
                Array.from(document.querySelectorAll<HTMLButtonElement>('button[aria-label="Print"]')).some(
                    (button) => !button.disabled && button.checkVisibility(),
                ),
            {timeout: VIEWER_SMOKE_OPEN_TIMEOUT_MS},
        );
        let printButton: Awaited<ReturnType<typeof session.page.$>> = null;
        for (const candidate of await session.page.$$('button[aria-label="Print"]')) {
            if (await candidate.evaluate((button) => !(button as HTMLButtonElement).disabled && button.checkVisibility())) {
                printButton = candidate;
                break;
            }
        }
        await clickAsUser(session.page, printButton!);
        const rangeInput = await session.page.waitForSelector('[role="dialog"] input[aria-label="Page range"]', {
            timeout: 15_000,
            visible: true,
        });
        await clickAsUser(session.page, rangeInput!);
        await session.page.keyboard.type('1, 3');
        const submit = await session.page.waitForSelector(
            '::-p-xpath(//*[@role="dialog"]//button[normalize-space(.)="Print..."][not(@disabled)])',
            {
                timeout: 15_000,
                visible: true,
            },
        );
        await clickAsUser(session.page, submit!);

        await expect
            .poll(
                async () => {
                    try {
                        return (await PDFDocument.load(await readFile(printedPath), {updateMetadata: false})).getPageCount();
                    } catch {
                        return null;
                    }
                },
                {timeout: 60_000},
            )
            .toBe(2);
        const {stdout: printedText} = await execFileAsync(
            resolve(
                process.cwd(),
                'resources',
                'poppler',
                resolvePlatformArchTag(),
                'bin',
                process.platform === 'win32' ? 'pdftotext.exe' : 'pdftotext',
            ),
            [printedPath, '-'],
            {timeout: 30_000},
        );
        const printedPages = printedText.split('\f').filter((pageText) => pageText.trim().length > 0);
        expect(printedPages).toHaveLength(2);
        expect(printedPages[0]).toContain('Page 1 sample text');
        expect(printedPages[1]).toContain('Page 3 sample text');
    }, 120_000);

    it('prints a selected page of a tagged PDF', async () => {
        const fixturePath = resolve('tests/fixtures/electron/pdf-preservation/tagged.pdf');
        const sourceBytes = await readFile(fixturePath);
        const printDirectory = resolve(process.cwd(), '.devkit', 'tmp', `viewer-smoke-tagged-print-${Date.now()}`);
        const printedPath = join(printDirectory, 'printed.pdf');
        await mkdir(printDirectory, {recursive: true});
        onTestFinished(() =>
            rm(printDirectory, {
                force: true,
                recursive: true,
            }),
        );
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-smoke-tagged-print-${Date.now()}`,
            extraEnv: {
                EVB_PRINT_DIALOG_TEST_MODE: 'print-to-pdf',
                EVB_PRINT_DIALOG_TEST_OUTPUT_PATH: printedPath,
            },
        });
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForViewerInteractive(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await clickVisibleToolbarButton(session.page, 'Print');
        const rangeInput = await session.page.waitForSelector('[role="dialog"] input[aria-label="Page range"]', {
            timeout: 15_000,
            visible: true,
        });
        await clickAsUser(session.page, rangeInput!);
        await session.page.keyboard.type('1');
        const submit = await session.page.waitForSelector(
            '::-p-xpath(//*[@role="dialog"]//button[normalize-space(.)="Print..."][not(@disabled)])',
            {
                timeout: 15_000,
                visible: true,
            },
        );
        await clickAsUser(session.page, submit!);
        await expect
            .poll(
                async () => {
                    try {
                        return (await PDFDocument.load(await readFile(printedPath))).getPageCount();
                    } catch {
                        return null;
                    }
                },
                {timeout: 60_000},
            )
            .toBe(1);
        expect(await readFile(fixturePath)).toEqual(sourceBytes);
        if (process.env.EVB_SELECTED_PRINT_EVIDENCE) {
            await copyFile(printedPath, process.env.EVB_SELECTED_PRINT_EVIDENCE);
        }
    }, 120_000);

    it('extracts a page from the thumbnail menu into a new document', async () => {
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-smoke-extract-${Date.now()}.pdf`, 3);
        const sourceBytes = await readFile(fixturePath);
        const extractDirectory = resolve(process.cwd(), '.devkit', 'tmp', `viewer-smoke-extract-${Date.now()}`);
        const extractedPath = join(extractDirectory, 'extracted.pdf');
        await mkdir(extractDirectory, {recursive: true});
        onTestFinished(() =>
            rm(extractDirectory, {
                force: true,
                recursive: true,
            }),
        );
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-smoke-extract-${Date.now()}`,
            extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: extractedPath},
        });
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForViewerInteractive(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);

        await openDocumentSidebarTab(session.page, 'Pages');
        const thumbnailSelector = '.editor-pane.is-active [data-thumbnail-page="2"]';
        await session.page.waitForSelector(thumbnailSelector, {
            timeout: VIEWER_SMOKE_OPEN_TIMEOUT_MS,
            visible: true,
        });
        await clickAsUser(session.page, (await session.page.$(thumbnailSelector))!, {button: 'right'});
        const extractItem = await session.page.waitForSelector(
            '::-p-xpath(//*[@role="menuitem"][contains(normalize-space(.), "Extract to New PDF")])',
            {
                timeout: 15_000,
                visible: true,
            },
        );
        await clickAsUser(session.page, extractItem!);

        // The extracted page opens as its own one-page document.
        await expect
            .poll(async () => (await readToolbarPageIndicator(session.page)).totalPagesText?.replace(/\D+/gu, ''), {timeout: 60_000})
            .toBe('1');
        expect((await PDFDocument.load(await readFile(extractedPath), {updateMetadata: false})).getPageCount()).toBe(1);
        const {stdout: extractedText} = await execFileAsync(
            resolve(
                process.cwd(),
                'resources',
                'poppler',
                resolvePlatformArchTag(),
                'bin',
                process.platform === 'win32' ? 'pdftotext.exe' : 'pdftotext',
            ),
            [extractedPath, '-'],
            {timeout: 30_000},
        );
        expect(extractedText).toContain('Page 2 sample text');
        await expect(readFile(fixturePath)).resolves.toEqual(sourceBytes);
    }, 120_000);

    it('exports a page with a repaired cross-reference table as a decodable image', async () => {
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-smoke-export-image-${Date.now()}.pdf`, 2);
        const fixtureBytes = await readFile(fixturePath);
        // qpdf reconstructs this readable source and reports warning-success (3).
        await writeFile(fixturePath, fixtureBytes.toString('latin1').replace(/startxref\s+\d+/u, 'startxref\n0'), 'latin1');
        const sourceBytes = await readFile(fixturePath);
        const exportDirectory = resolve(process.cwd(), '.devkit', 'tmp', `viewer-smoke-export-image-${Date.now()}`);
        await mkdir(exportDirectory, {recursive: true});
        onTestFinished(() =>
            rm(exportDirectory, {
                force: true,
                recursive: true,
            }),
        );
        let session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-smoke-export-image-${Date.now()}`,
            extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: join(exportDirectory, 'exported.png')},
        });
        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForViewerInteractive(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);

        async function exportFirstPage() {
            await openDocumentSidebarTab(session.page, 'Pages');
            const thumbnailSelector = '.editor-pane.is-active [data-thumbnail-page="1"]';
            await session.page.waitForSelector(thumbnailSelector, {
                timeout: VIEWER_SMOKE_OPEN_TIMEOUT_MS,
                visible: true,
            });
            const thumbnail = await session.page.$(thumbnailSelector);
            await clickAsUser(session.page, thumbnail!, {button: 'right'});
            const exportItem = await session.page.waitForSelector(
                '::-p-xpath(//*[@role="menuitem"][contains(normalize-space(.), "Export Pages")])',
                {
                    timeout: 15_000,
                    visible: true,
                },
            );
            await clickAsUser(session.page, exportItem!);
            const exportAction = await session.page.waitForSelector(
                '::-p-xpath(//*[@role="dialog"]//button[normalize-space(.)="Export Images"])',
                {
                    timeout: 15_000,
                    visible: true,
                },
            );
            await clickAsUser(session.page, exportAction!);
        }
        await exportFirstPage();

        await expect
            .poll(async () => (await readdir(exportDirectory)).filter((name) => name.endsWith('.png')), {timeout: 60_000})
            .not.toEqual([]);
        const [exportedName] = (await readdir(exportDirectory)).filter((name) => name.endsWith('.png'));
        const image = decodePng(await readFile(join(exportDirectory, exportedName!)));
        const channels = image.data.length / (image.width * image.height);
        let inkPixels = 0;
        for (let offset = 0; offset < image.data.length; offset += channels) {
            if ((image.data[offset] ?? 255) < 128 && (image.data[offset + 1] ?? 255) < 128 && (image.data[offset + 2] ?? 255) < 128) {
                inkPixels += 1;
            }
        }
        // A portrait page carrying its line of text, not a blank or clipped raster.
        expect(image.height).toBeGreaterThan(image.width);
        expect(image.width).toBeGreaterThan(300);
        expect(inkPixels).toBeGreaterThan(100);
        await expect(readFile(fixturePath)).resolves.toEqual(sourceBytes);
        if (process.platform === 'linux' && process.getuid?.() !== 0) {
            const readOnlyDirectory = join(exportDirectory, 'read-only');
            await mkdir(readOnlyDirectory);
            await chmod(readOnlyDirectory, 0o555);
            try {
                session = await sessionFixture.restart({
                    clean: true,
                    sessionName: () => `e2e-searchpaint-export-refused-${Date.now()}`,
                    extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: join(readOnlyDirectory, 'refused.png')},
                });
                await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
                await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
                await waitForViewerInteractive(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
                await exportFirstPage();
                await session.page.waitForSelector('.app-toast-failure', {
                    visible: true,
                    timeout: 60_000,
                });
                const description = await session.page.$eval('.app-toast-failure', (toast) => toast.textContent ?? '');
                const evidenceDirectory = resolve('.devkit/evidence/searchpaint');
                await mkdir(evidenceDirectory, {recursive: true});
                await session.page.screenshot({
                    path: join(evidenceDirectory, `export-refusal-${process.env.SEARCHPAINT_PHASE ?? 'after'}.png`),
                });
                expect(description).toContain('EVB Viewer was not allowed to write in that folder.');
                expect(description).not.toMatch(/Error invoking remote method|pdfExport:images|EACCES|copyfile|\.tmp\b/u);
                expect(await readdir(readOnlyDirectory)).toEqual([]);
            } finally {
                await chmod(readOnlyDirectory, 0o755);
            }
        }
    }, 120_000);
});

runDjvuSmokeOrSkip('Electron E2E - DjVu Viewer Smoke', () => {
    const sessionFixture = createElectronE2ESessionFixture({sessionName: () => `e2e-djvu-viewer-smoke-${Date.now()}`});

    it('uses one thumbnail rail presentation and late-page activation contract for PDF and DjVu', async () => {
        let session = sessionFixture.getSession();
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-thumbnail-parity-pdf-${Date.now()}`,
        });
        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        const pdfPath = await createMultiPageTextFixturePdf(`thumbnail-parity-${Date.now()}.pdf`, 36);
        await openPdfInApp(session.page, pdfPath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        const pdf = await captureDocumentThumbnailParitySnapshot(session, 18);
        // The rail mounts the rows around the current page; wheel it up to
        // row 12 the way a user would before activating that row.
        const railCenter = await session.page.evaluate(() => {
            const rect = document
                .querySelector<HTMLElement>('.editor-pane.is-active [data-testid="document-thumbnail-list"]')
                ?.getBoundingClientRect();
            return rect
                ? {
                      x: rect.left + rect.width / 2,
                      y: rect.top + rect.height / 2,
                  }
                : null;
        });
        if (!railCenter) {
            throw new Error('The PDF thumbnail rail is not visible');
        }
        await session.page.mouse.move(railCenter.x, railCenter.y);
        const isRow12InView = () =>
            session.page.evaluate(() => {
                const rail = document
                    .querySelector<HTMLElement>('.editor-pane.is-active [data-testid="document-thumbnail-list"]')
                    ?.getBoundingClientRect();
                const row = document
                    .querySelector<HTMLElement>('.editor-pane.is-active [data-thumbnail-page="12"]')
                    ?.getBoundingClientRect();
                return Boolean(rail && row && row.top >= rail.top && row.bottom <= rail.bottom);
            });
        for (let step = 0; step < 40 && !(await isRow12InView()); step += 1) {
            await session.page.mouse.wheel({deltaY: -80});
            await waitForAnimationFrames(session.page, 2);
        }
        expect(await isRow12InView()).toBe(true);
        await session.page.focus('.editor-pane.is-active [data-thumbnail-page="12"]');
        await session.page.keyboard.press('Enter');
        await waitForToolbarCurrentPage(session.page, 12);
        await goToPageViaToolbar(session.page, 18);
        await waitForToolbarCurrentPage(session.page, 18);

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-thumbnail-parity-djvu-${Date.now()}`,
        });
        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await openDjvuInApp(session.page, djvuFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForFunctionInPage(
            session.page,
            () => {
                const banner = document.querySelector<HTMLElement>('.editor-pane.is-active .djvu-banner');
                const chassis = document.querySelector<HTMLElement>('.editor-pane.is-active .document-viewer-chassis');
                const viewport = chassis?.querySelector<HTMLElement>('[data-open-surface-phase]') ?? null;
                return Boolean(
                    banner &&
                    viewport?.dataset.openSurfacePhase === 'ready' &&
                    chassis?.dataset.openSurfacePresentation === 'committed' &&
                    chassis.dataset.openSurfaceHasRender === 'true' &&
                    chassis.dataset.openSurfaceHasViewport === 'true',
                );
            },
            {timeout: DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS},
        );
        const djvu = await captureDocumentThumbnailParitySnapshot(session, 18);

        for (const {documentKind, snapshot} of [
            {
                documentKind: 'PDF',
                snapshot: pdf,
            },
            {
                documentKind: 'DjVu',
                snapshot: djvu,
            },
        ]) {
            const firstBadFrameIndex = snapshot.observedCurrentPages.findIndex((page) => page !== 18);
            const firstBadFrame =
                firstBadFrameIndex < 0
                    ? null
                    : {
                          frame: firstBadFrameIndex + 1,
                          observedPage: snapshot.observedCurrentPages[firstBadFrameIndex],
                      };
            const detail = JSON.stringify({
                documentKind,
                firstBadFrame,
                observedCurrentPages: snapshot.observedCurrentPages,
            });
            expect(snapshot.activeTab, detail).toBe('Pages');
            expect(snapshot.currentPage, detail).toBe(18);
            expect(snapshot.currentVisible, detail).toBe(true);
            expect(snapshot.observedCurrentPages.length, detail).toBeGreaterThan(0);
            expect(
                snapshot.observedCurrentPages.every((page) => page === 18),
                detail,
            ).toBe(true);
        }
        expect(djvu.rail).toEqual(pdf.rail);
        expect(djvu.item).toEqual(pdf.item);
        expect(djvu.frame).toEqual(pdf.frame);
        expect(djvu.label).toEqual(pdf.label);
    }, 150_000);

    it('keeps toolbar zoom equal to painted PDF and DjVu pages through fit and zoom input', async () => {
        const session = await sessionFixture.restart({clean: true});
        const page = session.page;
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }
        const pdfPath = await createMultiPageTextFixturePdf(`zoom-owner-${Date.now()}.pdf`, 2);
        const pdf = await PDFDocument.load(await readFile(pdfPath));
        const pdfSize = pdf.getPage(0).getSize();
        await openDjvuInApp(page, djvuFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForDjvuLoaded(page, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        const djvuSize = await page.evaluate(async (path: ReturnType<typeof requireDocumentRef>) => {
            const info = await (window as IE2EWindow).electronAPI!.djvu.getPageSourceInfo(path, 1);
            return info.pageSize;
        }, requireDocumentRef(djvuFixture.path));
        const isMac = await page.evaluate(() => /Mac/iu.test(navigator.platform));
        for (const fixture of [
            {
                kind: 'djvu',
                path: djvuFixture.path,
                width: (djvuSize.width * 72) / djvuSize.dpi,
                height: (djvuSize.height * 72) / djvuSize.dpi,
            },
            {
                kind: 'pdf',
                path: pdfPath,
                ...pdfSize,
            },
        ]) {
            if (fixture.kind === 'pdf') {
                await openPdfInApp(page, fixture.path, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
                await waitForPdfLoaded(page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
            }
            const readPaintedZoom = () =>
                page.evaluate(
                    (size: {width: number; height: number}) => {
                        const host = document.querySelector<HTMLElement>(
                            '.editor-pane.is-active .workspace-host[data-workspace-active="true"]',
                        );
                        const visual = Array.from(
                            host?.querySelectorAll<HTMLImageElement | HTMLCanvasElement>(
                                '[data-document-page-number="1"] img[data-testid="document-page-source-image"], .page_container[data-page="1"] .page_canvas canvas',
                            ) ?? [],
                        ).find((element) => element.getBoundingClientRect().width > 0 && element.checkVisibility());
                        const painted =
                            visual instanceof HTMLImageElement
                                ? visual.complete && visual.naturalWidth > 0
                                : Boolean(visual && visual.width > 0);
                        const bounds = visual?.getBoundingClientRect();
                        const zoomText =
                            Array.from(document.querySelectorAll<HTMLElement>('.zoom-controls-display')).find((element) =>
                                element.checkVisibility(),
                            )?.textContent ?? '';
                        const toolbar = (window as IE2EWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.effectiveZoom;
                        return {
                            painted,
                            toolbar,
                            display: Number.parseInt(zoomText, 10) / 100,
                            widthZoom: (bounds?.width ?? 0) / size.width,
                            heightZoom: (bounds?.height ?? 0) / size.height,
                        };
                    },
                    {
                        width: fixture.width,
                        height: fixture.height,
                    },
                );
            const check = async (step: string) => {
                console.info('[zoom-owner-before]', fixture.kind, step, await readPaintedZoom());
                await expect
                    .poll(
                        async () => {
                            const sample = await readPaintedZoom();
                            return (
                                sample.painted &&
                                typeof sample.toolbar === 'number' &&
                                Math.abs(sample.toolbar - sample.widthZoom) * fixture.width <= 1 &&
                                Math.abs(sample.toolbar - sample.heightZoom) * fixture.height <= 1 &&
                                Math.abs(sample.display - sample.toolbar) <= 0.0051
                            );
                        },
                        {
                            timeout: 10_000,
                            message: `${fixture.kind}: ${step}`,
                        },
                    )
                    .toBe(true);
                console.info('[zoom-owner]', fixture.kind, step, await readPaintedZoom());
            };
            await check('open fit-width');
            for (const axis of ['Height', 'Width']) {
                await clickAsUser(page, '.zoom-controls-display');
                await clickFoundAsUser(
                    page,
                    (label: string) =>
                        Array.from(document.querySelectorAll<HTMLButtonElement>('button.zoom-toggle-btn')).find(
                            (button) => button.textContent?.includes(label) && button.checkVisibility(),
                        ),
                    `Fit ${axis}`,
                    {description: `Fit ${axis} in the zoom menu`},
                );
                await page.keyboard.press('Escape');
                await waitForWorkspaceToolbarSnapshot(
                    page,
                    {zoomMode: axis === 'Height' ? 'fit-height' : 'fit-width'},
                    {timeoutMs: 10_000},
                );
                await check(`fit-${axis.toLowerCase()}`);
            }
            await activateMenuItemAsUser(page, {accelerator: 'CmdOrCtrl+0'});
            await waitForWorkspaceToolbarSnapshot(page, {effectiveZoom: 1}, {timeoutMs: 10_000});
            await check('actual size');
            for (const accelerator of ['CmdOrCtrl+=', 'CmdOrCtrl+-']) {
                await activateMenuItemAsUser(page, {accelerator});
                await waitForWorkspaceToolbarSnapshot(page, {effectiveZoom: accelerator.endsWith('=') ? 1.25 : 1}, {timeoutMs: 10_000});
                await check(accelerator);
            }
            const point = await page.evaluate(() => {
                const viewport = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active .workspace-host[data-workspace-active="true"] [data-document-viewer-chassis-viewport]',
                )!;
                const bounds = viewport.getBoundingClientRect();
                return {
                    x: bounds.left + bounds.width / 2,
                    y: bounds.top + bounds.height / 2,
                };
            });
            const beforeWheel = (await readPaintedZoom()).toolbar!;
            await page.mouse.move(point.x, point.y);
            await page.keyboard.down(isMac ? 'Meta' : 'Control');
            await page.mouse.wheel({deltaY: 120});
            await page.keyboard.up(isMac ? 'Meta' : 'Control');
            await expect.poll(async () => (await readPaintedZoom()).toolbar!, {timeout: 10_000}).toBeLessThan(beforeWheel - 0.005);
            await check('wheel zoom');
        }
    }, 180_000);

    it('uses the shared macOS Control-scroll and Command-zoom policy for DjVu', async () => {
        let session = sessionFixture.getSession();
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-macos-wheel-modifiers-${Date.now()}`,
        });
        const isMac = await session.page.evaluate(() => /Mac|iPhone|iPad|iPod/i.test(navigator.platform));
        if (!isMac) {
            return;
        }

        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await openDjvuInApp(session.page, djvuFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForDjvuLoaded(session.page, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        const point = await session.page.evaluate(() => {
            const surface = document.querySelector<HTMLElement>('[data-testid="document-page-source-viewer"]');
            const viewport = surface?.closest<HTMLElement>('[data-document-viewer-chassis-viewport]');
            if (!viewport) {
                return null;
            }
            viewport.scrollTop = 0;
            const samples: NonNullable<IMacWheelE2EWindow['__macWheelModifierSamples']> = [];
            viewport.addEventListener('wheel', (event) => {
                queueMicrotask(() =>
                    samples.push({
                        ctrlKey: event.ctrlKey,
                        defaultPrevented: event.defaultPrevented,
                        metaKey: event.metaKey,
                    }),
                );
            });
            (window as IMacWheelE2EWindow).__macWheelModifierSamples = samples;
            const rect = viewport.getBoundingClientRect();
            return {
                x: Math.round(rect.left + rect.width / 2),
                y: Math.round(rect.top + rect.height / 2),
            };
        });
        expect(point).not.toBeNull();
        if (!point) {
            return;
        }

        const toolbarBefore = await getWorkspaceToolbarSnapshot(session.page);
        await session.page.mouse.move(point.x, point.y);
        await session.page.keyboard.down('Control');
        for (let index = 0; index < 20; index += 1) {
            await session.page.mouse.wheel({deltaY: 240});
        }
        await session.page.keyboard.up('Control');
        await waitForFunctionInPage(
            session.page,
            () => {
                const surface = document.querySelector<HTMLElement>('[data-testid="document-page-source-viewer"]');
                return (surface?.closest<HTMLElement>('[data-document-viewer-chassis-viewport]')?.scrollTop ?? 0) > 20;
            },
            {timeout: 5_000},
        );
        const toolbarAfterControl = await getWorkspaceToolbarSnapshot(session.page);

        await session.page.keyboard.down('Meta');
        for (let index = 0; index < 12; index += 1) {
            await session.page.mouse.wheel({deltaY: 18});
        }
        await session.page.keyboard.up('Meta');
        await session.page.evaluate(async () => {
            await new Promise((resolve) => setTimeout(resolve, 500));
        });
        const modifierSamplesAfterMeta = await session.page.evaluate(() => (window as IMacWheelE2EWindow).__macWheelModifierSamples ?? []);
        const toolbarAfterMetaInput = await getWorkspaceToolbarSnapshot(session.page);
        const modifierDetail = JSON.stringify({
            modifierSamplesAfterMeta,
            toolbarAfterControl,
            toolbarAfterMetaInput,
        });
        expect(
            modifierSamplesAfterMeta.some((sample) => sample.metaKey && sample.defaultPrevented),
            modifierDetail,
        ).toBe(true);
        expect(toolbarAfterMetaInput?.effectiveZoom ?? Number.POSITIVE_INFINITY, modifierDetail).toBeLessThan(
            (toolbarAfterControl?.effectiveZoom ?? 0) - 0.005,
        );
        const result = await session.page.evaluate(() => {
            const surface = document.querySelector<HTMLElement>('[data-testid="document-page-source-viewer"]');
            return {
                samples: (window as IMacWheelE2EWindow).__macWheelModifierSamples ?? [],
                scrollTop: surface?.closest<HTMLElement>('[data-document-viewer-chassis-viewport]')?.scrollTop ?? 0,
            };
        });

        expect(toolbarAfterControl?.effectiveZoom).toBeCloseTo(toolbarBefore?.effectiveZoom ?? 0, 5);
        expect(result.scrollTop).toBeGreaterThan(20);
        expect(
            result.samples.some((sample) => sample.ctrlKey && !sample.metaKey && !sample.defaultPrevented),
            JSON.stringify(result.samples),
        ).toBe(true);
        expect(
            result.samples.some((sample) => sample.metaKey && sample.defaultPrevented),
            modifierDetail,
        ).toBe(true);
    }, 120_000);

    it('searches deterministic late-page native DjVu text through the common sidebar with visible result geometry', async (context) => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-native-search-${Date.now()}`,
        });

        const searchFixture = await createNativeDjvuLatePageSearchFixture();
        if (!searchFixture.path) {
            console.info(`SKIPPED (native tool unavailable): ${searchFixture.reason}`);
            context.skip();
            return;
        }

        const rendererErrors: string[] = [];
        const onConsole = (message: {type: () => string; text: () => string}) => {
            if (message.type() !== 'error') {
                return;
            }
            const text = message.text();
            if (text.includes('[renderer-guard]') || text.includes('Unhandled window error')) {
                rendererErrors.push(text);
            }
        };
        const onPageError = (error: unknown) => {
            rendererErrors.push(`pageerror:${getErrorMessage(error)}`);
        };
        session.page.on('console', onConsole);
        session.page.on('pageerror', onPageError);

        try {
            await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
            await openDjvuInApp(session.page, searchFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
            await waitForDjvuLoaded(session.page, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
            await ensureSidebarOpen(session.page);

            const progressProbeInstalled = await session.page.evaluate(() => {
                const probeWindow = window as IDjvuNativeSearchProgressWindow;
                probeWindow.__djvuNativeSearchProgressProbe?.unsubscribe();
                const events: IDjvuNativeSearchProgressEvent[] = [];
                const unsubscribe = probeWindow.electronAPI?.djvu.onTextSearchProgress((progress) => {
                    events.push({
                        processed: progress.processed,
                        requestId: progress.requestId,
                        ...(progress.status ? {status: progress.status} : {}),
                        total: progress.total,
                    });
                });
                if (!unsubscribe) {
                    return false;
                }
                probeWindow.__djvuNativeSearchProgressProbe = {
                    events,
                    unsubscribe,
                };
                return true;
            });
            expect(progressProbeInstalled).toBe(true);

            await openDocumentSidebarTab(session.page, 'Search');

            await waitForFunctionInPage(
                session.page,
                () => {
                    const input = document.querySelector<HTMLInputElement>(
                        '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-bar input',
                    );
                    const rect = input?.getBoundingClientRect();
                    return Boolean(rect && rect.width > 20 && rect.height > 10);
                },
                {timeout: 10_000},
            );
            const searchInput = await session.page.$('.editor-pane.is-active [data-testid="document-sidebar"] .document-search-bar input');
            expect(searchInput).not.toBeNull();
            await searchInput!.type(searchFixture.sentinel);
            await clickAsUser(session.page, SIDEBAR_SEARCH_RUN_BUTTON);

            await waitForFunctionInPage(
                session.page,
                (args: {pageNumber: number; sentinel: string}) => {
                    const resultHighlights = Array.from(
                        document.querySelectorAll<HTMLElement>(
                            '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-result-highlight',
                        ),
                    );
                    const groupLabel =
                        document.querySelector<HTMLElement>(
                            '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results-group-label',
                        )?.textContent ?? '';
                    const spinner = document.querySelector(
                        '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-results-spinner',
                    );
                    return (
                        !spinner &&
                        groupLabel.includes(String(args.pageNumber)) &&
                        resultHighlights.length === 2 &&
                        resultHighlights.every((highlight) => highlight.textContent?.trim() === args.sentinel)
                    );
                },
                {timeout: 60_000},
                {
                    pageNumber: searchFixture.pageNumber,
                    sentinel: searchFixture.sentinel,
                },
            );

            const completedProgressEvents = await session.page.evaluate(
                () => (window as IDjvuNativeSearchProgressWindow).__djvuNativeSearchProgressProbe?.events ?? [],
            );
            expect(
                completedProgressEvents.some(
                    (event) => event.status === 'running' && event.processed > 0 && event.processed < searchFixture.pageCount,
                ),
                JSON.stringify(completedProgressEvents),
            ).toBe(true);
            expect(completedProgressEvents.at(-1), JSON.stringify(completedProgressEvents)).toMatchObject({
                processed: searchFixture.pageCount,
                status: 'success',
                total: searchFixture.pageCount,
            });

            await waitForToolbarCurrentPage(session.page, searchFixture.pageNumber, 30_000);
            await waitForFunctionInPage(
                session.page,
                (pageNumber: number) => {
                    const page = document.querySelector<HTMLElement>(
                        `[data-testid="document-page-source-page"][data-page-number="${String(pageNumber)}"]`,
                    );
                    const highlights = page?.querySelectorAll<HTMLElement>('[data-testid="document-page-source-search-highlight"]');
                    return (
                        highlights?.length === 2 &&
                        Array.from(highlights).filter((highlight) => highlight.dataset.searchHighlightCurrent === 'true').length === 1
                    );
                },
                {timeout: 30_000},
                searchFixture.pageNumber,
            );

            await goToPageViaToolbar(session.page, 1);
            await waitForFunctionInPage(
                session.page,
                (pageNumber: number) => {
                    const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active [data-document-viewer-chassis-viewport]');
                    const page = viewer?.querySelector<HTMLElement>(
                        `[data-testid="document-page-source-page"][data-page-number="${String(pageNumber)}"]`,
                    );
                    const image = page?.querySelector<HTMLImageElement>('[data-testid="document-page-source-image"]');
                    if (!viewer || !page || !image?.complete || image.naturalWidth <= 0) {
                        return false;
                    }
                    const viewerRect = viewer.getBoundingClientRect();
                    const pageRect = page.getBoundingClientRect();
                    return Math.min(viewerRect.bottom, pageRect.bottom) - Math.max(viewerRect.top, pageRect.top) > 8;
                },
                {timeout: 30_000},
                1,
            );
            expect(
                await session.page.$$eval(
                    '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-result',
                    (results) => results.length,
                ),
            ).toBe(2);
            await clickFoundAsUser(
                session.page,
                () =>
                    document.querySelectorAll<HTMLElement>(
                        '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-result',
                    )[1],
                null,
                {description: 'the second search result'},
            );
            await waitForToolbarCurrentPage(session.page, searchFixture.pageNumber, 30_000);

            await waitForFunctionInPage(
                session.page,
                (pageNumber: number) => {
                    const page = document.querySelector<HTMLElement>(
                        `[data-testid="document-page-source-page"][data-page-number="${String(pageNumber)}"]`,
                    );
                    const highlights = Array.from(
                        page?.querySelectorAll<HTMLElement>('[data-testid="document-page-source-search-highlight"]') ?? [],
                    );
                    return (
                        highlights.length === 2 &&
                        highlights.some(
                            (highlight) =>
                                highlight.dataset.searchResultIndex === '1' && highlight.dataset.searchHighlightCurrent === 'true',
                        )
                    );
                },
                {timeout: 30_000},
                searchFixture.pageNumber,
            );

            const searchEvidence = await session.page.evaluate((pageNumber: number) => {
                const page = document.querySelector<HTMLElement>(
                    `[data-testid="document-page-source-page"][data-page-number="${String(pageNumber)}"]`,
                );
                const pageRect = page?.getBoundingClientRect() ?? null;
                const highlights = Array.from(
                    page?.querySelectorAll<HTMLElement>('[data-testid="document-page-source-search-highlight"]') ?? [],
                ).map((highlight) => {
                    const rect = highlight.getBoundingClientRect();
                    return {
                        background: window.getComputedStyle(highlight).backgroundColor,
                        bottom: rect.bottom,
                        current: highlight.dataset.searchHighlightCurrent === 'true',
                        height: rect.height,
                        left: rect.left,
                        resultIndex: Number(highlight.dataset.searchResultIndex),
                        right: rect.right,
                        top: rect.top,
                        width: rect.width,
                    };
                });
                const progressEvents = (window as IDjvuNativeSearchProgressWindow).__djvuNativeSearchProgressProbe?.events ?? [];
                return {
                    highlights,
                    pageRect: pageRect
                        ? {
                              bottom: pageRect.bottom,
                              left: pageRect.left,
                              right: pageRect.right,
                              top: pageRect.top,
                          }
                        : null,
                    progressEvents,
                    runtimeErrorText: document.querySelector<HTMLElement>('.app-toast-failure')?.textContent?.trim() ?? '',
                    workspaceErrorText: document.querySelector<HTMLElement>('.app-toast-failure')?.textContent?.trim() ?? '',
                };
            }, searchFixture.pageNumber);

            expect(searchEvidence.highlights).toHaveLength(2);
            expect(searchEvidence.highlights.filter((highlight) => highlight.current)).toHaveLength(1);
            expect(searchEvidence.highlights.find((highlight) => highlight.current)?.resultIndex).toBe(1);
            expect(searchEvidence.pageRect).not.toBeNull();
            for (const highlight of searchEvidence.highlights) {
                expect(highlight.width).toBeGreaterThan(2);
                expect(highlight.height).toBeGreaterThan(2);
                expect(highlight.background).not.toBe('rgba(0, 0, 0, 0)');
                expect(highlight.left).toBeGreaterThanOrEqual(searchEvidence.pageRect!.left);
                expect(highlight.right).toBeLessThanOrEqual(searchEvidence.pageRect!.right);
                expect(highlight.top).toBeGreaterThanOrEqual(searchEvidence.pageRect!.top);
                expect(highlight.bottom).toBeLessThanOrEqual(searchEvidence.pageRect!.bottom);
            }

            // Also verify intrinsic DjVu rotation aligns the native search highlight with the measured MARKER ink edges before and after zoom.
            const rotatedOrientation = MEASURED_SEARCH_MARKER_ORIENTATIONS[1]!;
            const rotatedPath = createFixturePath('djvu-rotated-search-marker', '.djvu');
            onTestFinished(async () => {
                await rm(rotatedPath, {force: true}).catch(() => undefined);
            });
            await writeFile(rotatedPath, buildSearchMarkerDjvu(rotatedOrientation.infoFlag));
            await openDjvuInApp(session.page, rotatedPath, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
            await waitForDjvuLoaded(session.page, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
            await ensureSidebarOpen(session.page);
            await openDocumentSidebarTab(session.page, 'Search');
            const rotatedInputSelector = '.editor-pane.is-active [data-testid="document-sidebar"] .document-search-bar input';
            await clickAsUser(session.page, rotatedInputSelector);
            await session.page.evaluate((selector: string) => {
                document.querySelector<HTMLInputElement>(selector)?.select();
            }, rotatedInputSelector);
            await session.page.keyboard.press('Backspace');
            await session.page.keyboard.type('MARKER');
            await clickAsUser(session.page, SIDEBAR_SEARCH_RUN_BUTTON);
            await waitForFunctionInPage(
                session.page,
                () => {
                    const page = document.querySelector<HTMLElement>(
                        '.editor-pane.is-active [data-testid="document-page-source-page"][data-page-number="1"]',
                    );
                    const img = page?.querySelector<HTMLImageElement>('[data-testid="document-page-source-image"]');
                    const highlights = page?.querySelectorAll<HTMLElement>('[data-testid="document-page-source-search-highlight"]');
                    return Boolean(img?.complete && img.naturalWidth > 0 && highlights && highlights.length === 1);
                },
                {timeout: 30_000},
            );
            const readRotatedRelativeHighlight = () =>
                session.page.evaluate(() => {
                    const page = document.querySelector<HTMLElement>(
                        '.editor-pane.is-active [data-testid="document-page-source-page"][data-page-number="1"]',
                    );
                    const imgRect = page
                        ?.querySelector<HTMLImageElement>('[data-testid="document-page-source-image"]')
                        ?.getBoundingClientRect();
                    const hlRect = page
                        ?.querySelector<HTMLElement>('[data-testid="document-page-source-search-highlight"]')
                        ?.getBoundingClientRect();
                    if (!imgRect || !hlRect || imgRect.width <= 0 || imgRect.height <= 0) {
                        return null;
                    }
                    return {
                        imgWidth: imgRect.width,
                        left: (hlRect.left - imgRect.left) / imgRect.width,
                        top: (hlRect.top - imgRect.top) / imgRect.height,
                        right: (hlRect.right - imgRect.left) / imgRect.width,
                        bottom: (hlRect.bottom - imgRect.top) / imgRect.height,
                    };
                });
            const assertRotatedEdges = (actual: NonNullable<Awaited<ReturnType<typeof readRotatedRelativeHighlight>>>) => {
                const {inkEdges, renderWidth, renderHeight} = rotatedOrientation;
                expect(actual.left).toBeCloseTo(inkEdges.left / renderWidth, 1);
                expect(actual.top).toBeCloseTo(inkEdges.top / renderHeight, 1);
                expect(actual.right).toBeCloseTo(inkEdges.right / renderWidth, 1);
                expect(actual.bottom).toBeCloseTo(inkEdges.bottom / renderHeight, 1);
                expect(Math.abs(actual.left - inkEdges.left / renderWidth)).toBeLessThan(0.02);
                expect(Math.abs(actual.top - inkEdges.top / renderHeight)).toBeLessThan(0.02);
                expect(Math.abs(actual.right - inkEdges.right / renderWidth)).toBeLessThan(0.02);
                expect(Math.abs(actual.bottom - inkEdges.bottom / renderHeight)).toBeLessThan(0.02);
            };
            const beforeZoom = await readRotatedRelativeHighlight();
            expect(beforeZoom).not.toBeNull();
            assertRotatedEdges(beforeZoom!);
            await clickVisibleToolbarButton(session.page, 'Zoom In');
            await waitForFunctionInPage(
                session.page,
                (prevWidth: number) => {
                    const img = document.querySelector<HTMLImageElement>(
                        '.editor-pane.is-active [data-testid="document-page-source-page"][data-page-number="1"] [data-testid="document-page-source-image"]',
                    );
                    return Boolean(img && img.getBoundingClientRect().width > prevWidth + 2);
                },
                {timeout: 15_000},
                beforeZoom!.imgWidth,
            );
            const afterZoom = await readRotatedRelativeHighlight();
            expect(afterZoom).not.toBeNull();
            assertRotatedEdges(afterZoom!);

            expect(searchEvidence.workspaceErrorText).toBe('');
            expect(searchEvidence.runtimeErrorText).toBe('');
            expect(rendererErrors).toEqual([]);
        } finally {
            session.page.off('console', onConsole);
            session.page.off('pageerror', onPageError);
            await session.page
                .evaluate(() => {
                    const probeWindow = window as IDjvuNativeSearchProgressWindow;
                    probeWindow.__djvuNativeSearchProgressProbe?.unsubscribe();
                    delete probeWindow.__djvuNativeSearchProgressProbe;
                })
                .catch(() => undefined);
        }
    }, 120_000);

    it('keeps the live DjVu viewport intact while the common sidebar and virtual thumbnail rail settle', async () => {
        let session = sessionFixture.getSession();
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-sidebar-lifecycle-${Date.now()}`,
        });

        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await openDjvuInApp(session.page, djvuFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForDjvuLoaded(session.page, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        const initialToolbar = await waitForWorkspaceToolbarSnapshot(
            session.page,
            {
                currentPage: 1,
                minTotalPages: 1,
            },
            {timeoutMs: DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS},
        );
        expect(initialToolbar?.currentPage ?? 0).toBeGreaterThan(0);

        const sidebarWasVisible = await session.page.evaluate(() => {
            const sidebar = document.querySelector<HTMLElement>('.editor-pane.is-active [data-testid="document-sidebar"]');
            const rect = sidebar?.getBoundingClientRect();
            return Boolean(rect && rect.width > 10 && rect.height > 10);
        });
        if (sidebarWasVisible) {
            await clickVisibleToolbarButton(session.page, 'Toggle Sidebar');
            await waitForFunctionInPage(
                session.page,
                () => {
                    const sidebar = document.querySelector<HTMLElement>('.editor-pane.is-active [data-testid="document-sidebar"]');
                    const rect = sidebar?.getBoundingClientRect();
                    return !rect || rect.width <= 10 || rect.height <= 10;
                },
                {timeout: 10_000},
            );
        }

        const probeInstalled = await session.page.evaluate(() => {
            const host = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const surface = host?.querySelector<HTMLElement>('[data-testid="document-page-source-viewer"]');
            const viewport = surface?.closest<HTMLElement>('[data-document-viewer-chassis-viewport]');
            if (!host || !viewport) {
                return false;
            }
            const probe: IDjvuSidebarLifecycleProbe = {
                active: true,
                frames: [],
            };
            const sample = () => {
                if (!probe.active) {
                    return;
                }
                const viewportRect = viewport.getBoundingClientRect();
                const visiblePages = Array.from(viewport.querySelectorAll<HTMLElement>('[data-testid="document-page-source-page"]')).filter(
                    (page) => {
                        const rect = page.getBoundingClientRect();
                        return Math.min(rect.bottom, viewportRect.bottom) - Math.max(rect.top, viewportRect.top) > 8;
                    },
                );
                const readyVisiblePageCount = visiblePages.filter((page) => {
                    const image = page.querySelector<HTMLImageElement>(':scope > [data-testid="document-page-source-image"]');
                    return Boolean(image?.complete && image.naturalWidth > 0 && image.naturalHeight > 0);
                }).length;
                const banner = host.querySelector<HTMLElement>('.djvu-banner');
                const error = document.querySelector<HTMLElement>('.app-toast-failure');
                const runtimeError = document.querySelector<HTMLElement>('.app-toast-failure');
                const currentPage =
                    visiblePages.find((page) => {
                        const rect = page.getBoundingClientRect();
                        const viewportCenter = viewportRect.top + viewportRect.height / 2;
                        return rect.top <= viewportCenter && rect.bottom >= viewportCenter;
                    }) ??
                    visiblePages[0] ??
                    null;
                probe.frames.push({
                    busy: Boolean(
                        host.querySelector('.workspace-host__loading') ||
                        banner?.getAttribute('aria-busy') === 'true' ||
                        banner?.textContent?.includes('Opening DjVu'),
                    ),
                    currentPage: currentPage ? Number.parseInt(currentPage.dataset.pageNumber ?? '', 10) || null : null,
                    errorText: error?.textContent?.trim() ?? '',
                    readyVisiblePageCount,
                    runtimeErrorText: runtimeError?.textContent?.trim() ?? '',
                    visiblePageCount: visiblePages.length,
                });
                window.requestAnimationFrame(sample);
            };
            (window as IDjvuSidebarLifecycleWindow).__djvuSidebarLifecycleProbe = probe;
            window.requestAnimationFrame(sample);
            return true;
        });
        expect(probeInstalled).toBe(true);

        await clickVisibleToolbarButton(session.page, 'Toggle Sidebar');
        await waitForFunctionInPage(
            session.page,
            () => {
                const sidebar = document.querySelector<HTMLElement>('.editor-pane.is-active [data-testid="document-sidebar"]');
                const rect = sidebar?.getBoundingClientRect();
                return Boolean(rect && rect.width > 10 && rect.height > 10);
            },
            {timeout: 10_000},
        );
        // The panel reaches its open size before the wrapper's documented width
        // transition finishes, and the sash rides the wrapper's clip edge for
        // the whole slide, so the shared boundary holds mid-slide as well. Wait
        // until the host stops reporting the slide and the wrapper has grown to
        // the width it was told to animate to; pressing on a sash that is still
        // travelling misses it and drags nothing.
        await waitForFunctionInPage(
            session.page,
            () => {
                const host = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
                const wrapper = host?.querySelector<HTMLElement>('.sidebar-wrapper');
                const sash = wrapper?.querySelector<HTMLElement>('.sidebar-resizer');
                const viewer = host?.querySelector<HTMLElement>('.workspace-main__viewer');
                if (!wrapper || !sash || !viewer) {
                    return false;
                }
                const targetWidth = Number.parseFloat(wrapper.style.width);
                const wrapperRect = wrapper.getBoundingClientRect();
                const sashRect = sash.getBoundingClientRect();
                const viewerRect = viewer.getBoundingClientRect();
                return Boolean(
                    wrapperRect.width > 10 &&
                    sashRect.width > 0 &&
                    viewerRect.width > 10 &&
                    !wrapper.classList.contains('is-resizing') &&
                    Number.isFinite(targetWidth) &&
                    Math.abs(wrapperRect.width - targetWidth) <= 1 &&
                    Math.abs(wrapperRect.right - sashRect.right) <= 1 &&
                    Math.abs(viewerRect.left - sashRect.right) <= 1,
                );
            },
            {timeout: 10_000},
        );

        const sidebarResize = await dragDocumentSidebarDividerBy(session, 120);
        const resizeDetail = JSON.stringify(sidebarResize);
        expect(sidebarResize.before.configuredSashWidth, resizeDetail).toBeGreaterThanOrEqual(5);
        expect(Math.abs(sidebarResize.before.sashWidth - sidebarResize.before.configuredSashWidth), resizeDetail).toBeLessThanOrEqual(1);
        expect(sidebarResize.before.sashBackground, resizeDetail).not.toBe('rgba(0, 0, 0, 0)');
        expect(sidebarResize.before.sashBackground, resizeDetail).not.toBe('rgb(255, 255, 255)');
        expect(Math.abs(sidebarResize.before.wrapperRight - sidebarResize.before.sashRight), resizeDetail).toBeLessThanOrEqual(1);
        expect(Math.abs(sidebarResize.before.viewerLeft - sidebarResize.before.sashRight), resizeDetail).toBeLessThanOrEqual(1);
        expect(sidebarResize.after.sidebarWidth, resizeDetail).toBeGreaterThan(sidebarResize.before.sidebarWidth + 80);
        await session.page.evaluate(async () => {
            await new Promise((resolve) => setTimeout(resolve, 600));
        });
        const lifecycleFrames = await session.page.evaluate(() => {
            const probe = (window as IDjvuSidebarLifecycleWindow).__djvuSidebarLifecycleProbe;
            if (!probe) {
                return [];
            }
            probe.active = false;
            return probe.frames;
        });
        const lifecycleDetail = JSON.stringify(lifecycleFrames);
        expect(lifecycleFrames.length, lifecycleDetail).toBeGreaterThan(10);
        expect(
            lifecycleFrames.every((frame) => !frame.busy),
            lifecycleDetail,
        ).toBe(true);
        expect(
            lifecycleFrames.every((frame) => frame.visiblePageCount > 0),
            lifecycleDetail,
        ).toBe(true);
        expect(
            lifecycleFrames.every((frame) => frame.readyVisiblePageCount > 0),
            lifecycleDetail,
        ).toBe(true);
        expect(
            lifecycleFrames.every((frame) => frame.errorText === ''),
            lifecycleDetail,
        ).toBe(true);
        expect(
            lifecycleFrames.every((frame) => frame.runtimeErrorText === ''),
            lifecycleDetail,
        ).toBe(true);
        expect(
            lifecycleFrames.every((frame) => frame.currentPage !== null),
            lifecycleDetail,
        ).toBe(true);

        const tabNames = await session.page.evaluate(() =>
            Array.from(document.querySelectorAll<HTMLElement>('.editor-pane.is-active [data-testid="document-sidebar"] [role="tab"]')).map(
                (tab) => tab.textContent?.trim() ?? '',
            ),
        );
        expect(tabNames).toEqual(['Pages', 'Bookmarks', 'Search']);
        await waitForFunctionInPage(
            session.page,
            () => {
                const activeTab = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active [data-testid="document-sidebar"] [role="tab"][aria-selected="true"]',
                );
                const rail = document.querySelector<HTMLElement>('.editor-pane.is-active [data-testid="document-thumbnail-list"]');
                return Boolean(
                    activeTab?.textContent?.trim() === 'Pages' &&
                    rail &&
                    rail.getBoundingClientRect().height > 100 &&
                    rail.querySelectorAll('[data-thumbnail-page]').length > 0,
                );
            },
            {timeout: 20_000},
        );

        const currentPage = initialToolbar?.currentPage ?? 1;
        await waitForFunctionInPage(
            session.page,
            (pageNumber: number) =>
                Boolean(
                    document.querySelector(
                        `.editor-pane.is-active [data-testid="document-page-source-page"][data-page-number="${String(pageNumber)}"]`,
                    ) &&
                    document.querySelector(
                        `.editor-pane.is-active [data-testid="document-thumbnail-list"] [data-thumbnail-page="${String(pageNumber)}"] [data-document-thumbnail-frame]`,
                    ),
                ),
            {timeout: 20_000},
            currentPage,
        );
        const djvuPageGeometry = await readBalancedScrollRegionGeometry(
            session,
            '.editor-pane.is-active [data-document-viewer-chassis-viewport]',
            `.editor-pane.is-active [data-testid="document-page-source-page"][data-page-number="${String(currentPage)}"]`,
        );
        expectDocumentScrollRegion(djvuPageGeometry, JSON.stringify({djvuPageGeometry}));
        const djvuThumbnailGeometry = await readBalancedScrollRegionGeometry(
            session,
            '.editor-pane.is-active [data-testid="document-thumbnail-list"]',
            `.editor-pane.is-active [data-testid="document-thumbnail-list"] [data-thumbnail-page="${String(currentPage)}"] [data-document-thumbnail-frame]`,
        );
        expectBalancedScrollRegion(djvuThumbnailGeometry, JSON.stringify({djvuThumbnailGeometry}));
        const sourceSidebarOwnership = await session.page.evaluate(() => {
            const shellContent = document.querySelector<HTMLElement>(
                '.editor-pane.is-active [data-testid="document-sidebar"] .app-sidebar-shell__content',
            );
            if (!shellContent) {
                throw new Error('Source sidebar shell content was not found');
            }
            const style = getComputedStyle(shellContent);
            return {
                gutter: style.scrollbarGutter,
                overflowY: style.overflowY,
            };
        });
        expect(sourceSidebarOwnership).toEqual({
            gutter: 'auto',
            overflowY: 'hidden',
        });

        const thumbnailProbe = await session.page.evaluate(async () => {
            interface IAspectRecord {
                placeholderRatio?: number;
                placeholderSeen?: boolean;
                renderedRatio?: number;
            }
            const rail = document.querySelector<HTMLElement>('.editor-pane.is-active [data-testid="document-thumbnail-list"]');
            if (!rail) {
                throw new Error('DjVu thumbnail rail was not found');
            }
            const aspects = new Map<number, IAspectRecord>();
            let active = true;
            let maxDomCount = 0;
            const sample = () => {
                if (!active) {
                    return;
                }
                const items = Array.from(rail.querySelectorAll<HTMLElement>('[data-thumbnail-page]'));
                maxDomCount = Math.max(maxDomCount, items.length);
                for (const item of items) {
                    const pageNumber = Number(item.dataset.thumbnailPage);
                    const frame = item.querySelector<HTMLElement>('[data-document-thumbnail-frame]');
                    const frameRect = frame?.getBoundingClientRect();
                    if (!frameRect || frameRect.width <= 0 || frameRect.height <= 0) {
                        continue;
                    }
                    const record = aspects.get(pageNumber) ?? {};
                    // The frame owns placeholder geometry before paint and
                    // must keep that exact aspect after its renderer arrives.
                    record.placeholderRatio ??= frameRect.width / frameRect.height;
                    record.placeholderSeen ||= Boolean(item.querySelector('.document-thumbnail-list__placeholder'));
                    const image = item.querySelector<HTMLImageElement>('img');
                    const canvas = item.querySelector<HTMLCanvasElement>('canvas');
                    if (image?.complete && image.naturalWidth > 0 && image.naturalHeight > 0) {
                        record.renderedRatio = frameRect.width / frameRect.height;
                    } else if (canvas && canvas.width > 0 && canvas.height > 0) {
                        record.renderedRatio = frameRect.width / frameRect.height;
                    }
                    aspects.set(pageNumber, record);
                }
                window.requestAnimationFrame(sample);
            };
            window.requestAnimationFrame(sample);
            for (let step = 1; step <= 28; step += 1) {
                const maxScrollTop = Math.max(0, rail.scrollHeight - rail.clientHeight);
                rail.scrollTop = (maxScrollTop * step) / 28;
                rail.dispatchEvent(new Event('scroll'));
                await new Promise((resolve) => setTimeout(resolve, 12));
            }
            const deadline = performance.now() + 20_000;
            while (performance.now() < deadline) {
                const matchedCount = [...aspects.values()].filter(
                    (record) => record.placeholderRatio !== undefined && record.renderedRatio !== undefined,
                ).length;
                if (matchedCount >= 3) {
                    break;
                }
                await new Promise((resolve) => setTimeout(resolve, 50));
            }
            active = false;
            const items = Array.from(rail.querySelectorAll<HTMLElement>('[data-thumbnail-page]'));
            const renderedCount = items.filter((item) => {
                const image = item.querySelector<HTMLImageElement>('img');
                const canvas = item.querySelector<HTMLCanvasElement>('canvas');
                return Boolean(
                    (image?.complete && image.naturalWidth > 0 && image.naturalHeight > 0) ||
                    (canvas && canvas.width > 0 && canvas.height > 0),
                );
            }).length;
            return {
                finalDomCount: items.length,
                maxDomCount,
                maxPageNumberSeen: Math.max(0, ...aspects.keys()),
                maxScrollTop: Math.max(0, rail.scrollHeight - rail.clientHeight),
                matchedAspects: [...aspects.entries()].flatMap(([pageNumber, record]) =>
                    record.placeholderRatio !== undefined && record.renderedRatio !== undefined
                        ? [
                              {
                                  pageNumber,
                                  placeholderRatio: record.placeholderRatio,
                                  renderedRatio: record.renderedRatio,
                              },
                          ]
                        : [],
                ),
                placeholderPagesSeen: [...aspects.values()].filter((record) => record.placeholderSeen).length,
                renderedCount,
                scrollTop: rail.scrollTop,
            };
        });
        const toolbar = await getWorkspaceToolbarSnapshot(session.page);
        const thumbnailDetail = JSON.stringify({
            thumbnailProbe,
            totalPages: toolbar?.totalPages,
        });
        expect(toolbar?.currentPage, thumbnailDetail).toBe(initialToolbar?.currentPage);
        expect(thumbnailProbe.maxPageNumberSeen, thumbnailDetail).toBeGreaterThan(50);
        expect(thumbnailProbe.maxScrollTop, thumbnailDetail).toBeGreaterThan(1_000);
        expect(thumbnailProbe.scrollTop, thumbnailDetail).toBeGreaterThan(1_000);
        expect(thumbnailProbe.maxDomCount, thumbnailDetail).toBeLessThanOrEqual(24);
        expect(thumbnailProbe.maxDomCount, thumbnailDetail).toBeLessThan(thumbnailProbe.maxPageNumberSeen);
        expect(thumbnailProbe.finalDomCount, thumbnailDetail).toBeLessThanOrEqual(24);
        expect(thumbnailProbe.renderedCount, thumbnailDetail).toBeGreaterThan(0);
        expect(thumbnailProbe.placeholderPagesSeen, thumbnailDetail).toBeGreaterThan(0);
        expect(thumbnailProbe.matchedAspects.length, thumbnailDetail).toBeGreaterThanOrEqual(3);
        // Every slot shares the document's one shape, and a placeholder has
        // the shape its rendered page takes, so a raster never moves the rail.
        const slotRatio = thumbnailProbe.matchedAspects[0]!.renderedRatio;
        expect(
            thumbnailProbe.matchedAspects.every(
                (sample) =>
                    Math.abs(sample.placeholderRatio - sample.renderedRatio) <= 0.03 && Math.abs(sample.renderedRatio - slotRatio) <= 0.03,
            ),
            thumbnailDetail,
        ).toBe(true);

        const errorSurface = await session.page.evaluate(() => ({
            runtimeError: document.querySelector<HTMLElement>('.app-toast-failure')?.textContent?.trim() ?? '',
            workspaceError: document.querySelector<HTMLElement>('.app-toast-failure')?.textContent?.trim() ?? '',
        }));
        expect(errorSurface.workspaceError).toBe('');
        expect(errorSurface.runtimeError).toBe('');
        expect(`${errorSurface.workspaceError} ${errorSurface.runtimeError}`).not.toMatch(/cancell?ed/iu);
    }, 150_000);

    it('preserves the DjVu viewport anchor and ready surface through separate split-divider drags', async () => {
        let session = sessionFixture.getSession();
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-split-resize-${Date.now()}`,
        });
        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await openDjvuInApp(session.page, djvuFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForDjvuLoaded(session.page, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await requireWorkspaceCommand(session.page, 'handleFitWidth');
        await requireWorkspaceCommand(session.page, 'handleGoToPage', [18]);
        await waitForWorkspaceToolbarSnapshot(session.page, {currentPage: 18}, {timeoutMs: 20_000});
        await nudgeActiveDocumentViewportWithWheel(session, 'djvu', 160);

        const sourcePaneId = await session.page.evaluate(
            () => document.querySelector<HTMLElement>('.editor-pane.is-active')?.dataset.editorPaneId ?? null,
        );
        expect(sourcePaneId).not.toBeNull();
        const userAnchor = await readSplitResizeViewportAnchor(session, sourcePaneId!, 'djvu');
        expect(userAnchor.busy).toBe(false);
        expect(userAnchor.scrollTop).toBeGreaterThan(0);
        expect(userAnchor.pageHeight).toBeGreaterThan(100);
        expect(userAnchor.readyVisiblePageCount).toBeGreaterThan(0);

        const retainedPaneId = await splitActivePaneWithEmptyEditor(session);
        expect(retainedPaneId).toBe(sourcePaneId);
        const afterSplit = await waitForSplitResizeViewportAnchor(session, retainedPaneId, 'djvu', userAnchor);
        expectSplitResizeAnchorPreserved(afterSplit, userAnchor);
        expect(afterSplit.busy).toBe(false);

        const probeInstalled = await installDjvuSplitResizeContinuityProbe(session, retainedPaneId);
        expect(probeInstalled).toBe(true);

        await dragEditorDividerToRatio(session, 0.32);
        const afterNarrowDrag = await waitForSplitResizeViewportAnchor(session, retainedPaneId, 'djvu', userAnchor);
        expectSplitResizeAnchorPreserved(afterNarrowDrag, userAnchor);
        expect(afterNarrowDrag.paneWidth).toBeLessThan(afterSplit.paneWidth - 100);

        await dragEditorDividerToRatio(session, 0.68);
        const afterWideDrag = await waitForSplitResizeViewportAnchor(session, retainedPaneId, 'djvu', userAnchor);
        expectSplitResizeAnchorPreserved(afterWideDrag, userAnchor);
        expect(afterWideDrag.paneWidth).toBeGreaterThan(afterNarrowDrag.paneWidth + 250);

        const continuityFrames = await stopDjvuSplitResizeContinuityProbe(session);
        const continuityDetail = JSON.stringify(continuityFrames);
        expect(continuityFrames.length, continuityDetail).toBeGreaterThan(20);
        expect(
            continuityFrames.every((frame) => !frame.busy),
            continuityDetail,
        ).toBe(true);
        expect(
            continuityFrames.every((frame) => frame.visiblePageCount > 0),
            continuityDetail,
        ).toBe(true);
        expect(
            continuityFrames.every((frame) => frame.readyVisiblePageCount > 0),
            continuityDetail,
        ).toBe(true);
    }, 120_000);

    it('keeps DjVu continuous wheel scroll geometry stable on the exact fixture', async () => {
        let session = sessionFixture.getSession();
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-continuous-scroll-${Date.now()}`,
        });

        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await triggerOpenPathInApp(session.page, djvuFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForDjvuLoaded(session.page, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForFunctionInPage(
            session.page,
            () => {
                const banner = document.querySelector<HTMLElement>('.editor-pane.is-active .djvu-banner');
                const viewport = document.querySelector<HTMLElement>('.editor-pane.is-active [data-document-viewer-chassis-viewport]');
                return Boolean(banner && viewport?.dataset.openSurfacePhase === 'ready');
            },
            {timeout: 10_000},
        );
        await configureDjvuWheelMetricStart(session);

        const samples = await collectDjvuWheelMetricSamples(session);
        const summary = summarizeDjvuWheelMetrics(samples);
        const summaryDetail = JSON.stringify(summary);

        expect(summary.sampleCount, summaryDetail).toBeGreaterThan(40);
        expect(samples[0]?.currentPage ?? 0, summaryDetail).toBeGreaterThanOrEqual(DJVU_VIDEO_START_PAGE - 1);
        expect(summary.finalPage ?? 0, summaryDetail).toBeGreaterThanOrEqual(30);
        expect(samples.at(-1)?.observedPage, summaryDetail).toBe(samples.at(-1)?.currentPage);
        expect(
            samples.every((sample) => sample.requestedPage === samples[0]?.committedPage),
            summaryDetail,
        ).toBe(true);
        expect(
            samples.every((sample) => sample.committedPage === samples[0]?.committedPage),
            summaryDetail,
        ).toBe(true);
        expect(samples.at(-1)!.scrollTop, summaryDetail).toBeGreaterThan(samples[0]!.scrollTop);
        expect(summary.monotonicScrollViolations, summaryDetail).toBe(0);
        expect(summary.virtualSpacerCount, summaryDetail).toBe(0);
        expect(summary.virtualSpacerHeight, summaryDetail).toBe(0);
        expect(summary.maxScrollHeightDelta, summaryDetail).toBeLessThanOrEqual(2);
        expect(summary.maxSurfaceHeightDelta, summaryDetail).toBeLessThanOrEqual(2);
        // The source viewer keeps a 12-page radius plus a short overlap while
        // the preceding viewport commit retires. Keep the cap tight enough to
        // catch an unbounded render window while allowing that transition.
        expect(summary.maxMountedPages, summaryDetail).toBeLessThanOrEqual(40);
        expect(summary.rangeTransitions, summaryDetail).toBeGreaterThan(3);
        expect(summary.maxVisibleGapPx, summaryDetail).toBeLessThanOrEqual(240);
        // A fast renderer may paint every sampled page before a skeleton frame
        // is observable. The invariant is visible occupancy, checked below,
        // rather than observing a particular placeholder implementation.
        expect(
            samples.every((sample) => sample.visiblePendingWithoutSkeletonCount === 0),
            summaryDetail,
        ).toBe(true);
        expect(
            samples.every((sample) => sample.visibleUnoccupiedCount === 0),
            summaryDetail,
        ).toBe(true);
        for (const sample of samples) {
            expect(sample.visibleShellCount, summaryDetail).toBeGreaterThan(0);
            expect(sample.pageNumbers).toEqual([...sample.pageNumbers].sort((left, right) => left - right));
            // Mounted pages are the union of current and outgoing destination
            // windows and need not be contiguous. Visible continuity is
            // asserted directly through gap and occupied-shell metrics above.
        }
    }, 120_000);

    it('settles on a fresh bounded surface after repeatedly pressing DjVu next', async () => {
        let session = sessionFixture.getSession();
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-rapid-next-${Date.now()}`,
        });

        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await openDjvuInApp(session.page, djvuFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForDjvuLoaded(session.page, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        const initialToolbar = await getWorkspaceToolbarSnapshot(session.page);
        if (initialToolbar?.continuousScroll) {
            await requireWorkspaceCommand(session.page, 'handleToggleContinuousScroll');
        }
        await requireWorkspaceCommand(session.page, 'handleGoToPage', [1]);
        await waitForWorkspaceToolbarSnapshot(
            session.page,
            {
                continuousScroll: false,
                currentPage: 1,
            },
            {timeoutMs: 20_000},
        );

        const clickSummary = await session.page.evaluate(async (clickCount: number) => {
            let clicks = 0;
            let maxImages = 0;
            let maxMountedPages = 0;
            for (let index = 0; index < clickCount; index += 1) {
                const pageControls = Array.from(document.querySelectorAll<HTMLElement>('.page-controls')).find((controls) => {
                    const rect = controls.getBoundingClientRect();
                    const style = getComputedStyle(controls);
                    return rect.width > 0 && rect.height > 0 && style.display !== 'none' && style.visibility !== 'hidden';
                });
                const buttons = Array.from(pageControls?.querySelectorAll<HTMLButtonElement>('button.toolbar-btn') ?? []);
                const nextButton = buttons[2];
                if (!nextButton || nextButton.disabled) {
                    break;
                }
                nextButton.click();
                clicks += 1;
                await new Promise((resolve) => setTimeout(resolve, 4));
                const viewport = document.querySelector<HTMLElement>('.editor-pane.is-active [data-document-viewer-chassis-viewport]');
                maxImages = Math.max(maxImages, viewport?.querySelectorAll('[data-testid="document-page-source-image"]').length ?? 0);
                maxMountedPages = Math.max(
                    maxMountedPages,
                    viewport?.querySelectorAll('[data-testid="document-page-source-page"]').length ?? 0,
                );
            }
            return {
                clicks,
                maxImages,
                maxMountedPages,
            };
        }, 75);
        const expectedPage = Math.min(initialToolbar?.totalPages ?? 1, clickSummary.clicks + 1);
        await waitForWorkspaceToolbarSnapshot(session.page, {currentPage: expectedPage}, {timeoutMs: 30_000});
        await waitForFunctionInPage(
            session.page,
            (pageNumber: number) => {
                const page = document.querySelector<HTMLElement>(
                    `.editor-pane.is-active [data-testid="document-page-source-page"][data-page-number="${String(pageNumber)}"]`,
                );
                const image = page?.querySelector<HTMLImageElement>(':scope > [data-testid="document-page-source-image"]');
                const runtimeError = document.querySelector<HTMLElement>('.app-toast-failure');
                const workspaceError = document.querySelector<HTMLElement>('.app-toast-failure');
                return (
                    page?.dataset.pageSourceVisual === 'fresh' &&
                    image?.complete &&
                    image.naturalWidth > 0 &&
                    image.naturalHeight > 0 &&
                    !runtimeError?.textContent?.trim() &&
                    !workspaceError?.textContent?.trim()
                );
            },
            {timeout: 30_000},
            expectedPage,
        );

        expect(clickSummary.clicks).toBeGreaterThanOrEqual(50);
        expect(clickSummary.maxMountedPages).toBeLessThanOrEqual(8);
        expect(clickSummary.maxImages).toBeLessThanOrEqual(5);
    }, 120_000);

    it('keeps paged fit-height DjVu wheel navigation committed through slow and rapid bursts', async () => {
        let session = sessionFixture.getSession();
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-paged-fit-height-scroll-${Date.now()}`,
        });

        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await openDjvuInApp(session.page, djvuFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForDjvuLoaded(session.page, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await requireWorkspaceCommand(session.page, 'handleFitHeight');
        const initialToolbar = await getWorkspaceToolbarSnapshot(session.page);
        if (initialToolbar?.continuousScroll) {
            await requireWorkspaceCommand(session.page, 'handleToggleContinuousScroll');
        }
        await requireWorkspaceCommand(session.page, 'handleGoToPage', [1]);
        await waitForWorkspaceToolbarSnapshot(
            session.page,
            {
                continuousScroll: false,
                currentPage: 1,
            },
            {timeoutMs: 20_000},
        );

        const viewportPoint = await session.page.evaluate(() => {
            const viewport = document.querySelector<HTMLElement>('.editor-pane.is-active [data-document-viewer-chassis-viewport]');
            const rect = viewport?.getBoundingClientRect();
            return rect
                ? {
                      x: Math.round(rect.left + rect.width / 2),
                      y: Math.round(rect.top + rect.height / 2),
                  }
                : null;
        });
        expect(viewportPoint).not.toBeNull();
        if (!viewportPoint) {
            return;
        }
        const waitForReadyCurrentPage = async (minimumPage: number) => {
            await waitForFunctionInPage(
                session.page,
                (minPage: number) => {
                    const toolbar = (window as typeof window & IDjvuWheelMetricWindow).__evbTestApi?.getActiveToolbarSnapshot?.();
                    const pageNumber = toolbar?.currentPage ?? 0;
                    const page = document.querySelector<HTMLElement>(
                        `.editor-pane.is-active [data-testid="document-page-source-page"][data-page-number="${String(pageNumber)}"]`,
                    );
                    const chassis = page?.closest<HTMLElement>('.document-viewer-chassis') ?? null;
                    const image = page?.querySelector<HTMLImageElement>(':scope > [data-testid="document-page-source-image"]');
                    return (
                        pageNumber >= minPage &&
                        page?.dataset.pageSourceVisual === 'fresh' &&
                        image?.complete &&
                        image.naturalWidth > 0 &&
                        image.naturalHeight > 0 &&
                        chassis?.dataset.viewportLifecycle === 'ready' &&
                        chassis.dataset.viewportRequestedPage === String(pageNumber) &&
                        chassis.dataset.viewportCommittedPage === String(pageNumber) &&
                        chassis.dataset.viewportVisualPage === String(pageNumber) &&
                        chassis.dataset.viewportVisualPresentation === 'canvas'
                    );
                },
                {timeout: 30_000},
                minimumPage,
            );
            return (await getWorkspaceToolbarSnapshot(session.page))?.currentPage ?? 0;
        };

        await session.page.mouse.move(viewportPoint.x, viewportPoint.y);
        const collectPagedState = () =>
            session.page.evaluate(() => {
                const toolbar = (window as typeof window & IDjvuWheelMetricWindow).__evbTestApi?.getActiveToolbarSnapshot?.();
                const viewport = document.querySelector<HTMLElement>('.editor-pane.is-active [data-document-viewer-chassis-viewport]');
                const chassis = viewport?.closest<HTMLElement>('.document-viewer-chassis') ?? null;
                const pages = Array.from(viewport?.querySelectorAll<HTMLElement>('[data-testid="document-page-source-page"]') ?? []);
                return {
                    clientHeight: viewport?.clientHeight ?? 0,
                    currentPage: toolbar?.currentPage ?? 0,
                    openSurfaceGeneration: chassis?.dataset.openSurfaceGeneration,
                    openSurfacePhase: viewport?.dataset.openSurfacePhase,
                    pages: pages.map((page) => ({
                        display: getComputedStyle(page).display,
                        height: Math.round(page.getBoundingClientRect().height),
                        imageReady: (() => {
                            const image = page.querySelector<HTMLImageElement>(':scope > [data-testid="document-page-source-image"]');
                            return Boolean(image?.complete && image.naturalWidth > 0 && image.naturalHeight > 0);
                        })(),
                        pageNumber: Number(page.dataset.pageNumber),
                        visual: page.dataset.pageSourceVisual,
                    })),
                    scrollHeight: viewport?.scrollHeight ?? 0,
                    scrollTop: viewport?.scrollTop ?? 0,
                    viewportCommittedPage: chassis?.dataset.viewportCommittedPage,
                    viewportLifecycle: chassis?.dataset.viewportLifecycle,
                    viewportRequestedPage: chassis?.dataset.viewportRequestedPage,
                    viewportStagedRenderPage: chassis?.dataset.viewportStagedRenderPage || null,
                    viewportStagedViewportPage: chassis?.dataset.viewportStagedViewportPage || null,
                    viewportVisualPage: chassis?.dataset.viewportVisualPage,
                    viewportVisualPresentation: chassis?.dataset.viewportVisualPresentation,
                };
            });
        const slowSamples: Array<Awaited<ReturnType<typeof collectPagedState>>> = [];
        for (let packet = 0; packet < 8; packet += 1) {
            await session.page.mouse.wheel({deltaY: 180});
            await new Promise((resolve) => setTimeout(resolve, 220));
            // Packet cadence does not bound rendering time. Observe the completed
            // transition before sampling; a lost commit still fails the ready wait.
            await waitForReadyCurrentPage(slowSamples.at(-1)?.currentPage ?? 1);
            slowSamples.push(await collectPagedState());
        }
        const slowState = slowSamples.at(-1)!;
        const slowDetail = JSON.stringify(slowState);
        for (const [index, sample] of slowSamples.entries()) {
            const detail = JSON.stringify(sample);
            const previousPage = index === 0 ? 1 : slowSamples[index - 1]!.currentPage;
            expect(sample.currentPage, detail).toBeGreaterThanOrEqual(previousPage);
            expect(sample.currentPage, detail).toBeLessThanOrEqual(previousPage + 1);
            expect(
                sample.pages.find((page) => page.pageNumber === sample.currentPage),
                detail,
            ).toMatchObject({
                display: 'block',
                imageReady: true,
                visual: 'fresh',
            });
            expect(sample.viewportLifecycle, detail).toBe('ready');
            expect(sample.viewportRequestedPage, detail).toBe(String(sample.currentPage));
            expect(sample.viewportCommittedPage, detail).toBe(String(sample.currentPage));
            expect(sample.viewportVisualPage, detail).toBe(String(sample.currentPage));
            expect(sample.viewportVisualPresentation, detail).toBe('canvas');
            expect(sample.viewportStagedRenderPage, detail).toBeNull();
            expect(sample.viewportStagedViewportPage, detail).toBeNull();
        }
        expect(slowState.currentPage, slowDetail).toBeGreaterThanOrEqual(5);
        expect(
            slowState.pages.find((page) => page.pageNumber === slowState.currentPage),
            slowDetail,
        ).toMatchObject({
            display: 'block',
            imageReady: true,
            visual: 'fresh',
        });
        const slowPage = await waitForReadyCurrentPage(5);
        for (let packet = 0; packet < 24; packet += 1) {
            await session.page.mouse.wheel({deltaY: 180});
            await new Promise((resolve) => setTimeout(resolve, 40));
        }
        const fastPage = await waitForReadyCurrentPage(slowPage + 1);
        expect(fastPage).toBeGreaterThan(slowPage);

        await requireWorkspaceCommand(session.page, 'handleGoToPage', [1]);
        expect(await waitForReadyCurrentPage(1)).toBe(1);

        // Turning back onto a page taller than the viewport continues from its end.
        await requireWorkspaceCommand(session.page, 'handleFitWidth');
        await requireWorkspaceCommand(session.page, 'handleGoToPage', [3]);
        await waitForWorkspaceToolbarSnapshot(session.page, {currentPage: 3}, {timeoutMs: 20_000});
        expect(await waitForReadyCurrentPage(3)).toBe(3);
        for (let attempt = 0; attempt < 5 && (await getWorkspaceToolbarSnapshot(session.page))?.currentPage !== 2; attempt += 1) {
            await session.page.mouse.wheel({deltaY: -180});
            await new Promise((resolve) => setTimeout(resolve, 300));
        }
        await waitForWorkspaceToolbarSnapshot(session.page, {currentPage: 2}, {timeoutMs: 20_000});
        expect(await waitForReadyCurrentPage(2)).toBe(2);
        const turnedBack = await collectPagedState();
        const maxTop = turnedBack.scrollHeight - turnedBack.clientHeight;
        expect(maxTop, JSON.stringify(turnedBack)).toBeGreaterThan(0);
        expect(Math.abs(turnedBack.scrollTop - maxTop), JSON.stringify(turnedBack)).toBeLessThanOrEqual(2);
    }, 120_000);

    it('keeps the DjVu render window ahead of monotonic projected trackpad scrolling', async () => {
        let session = sessionFixture.getSession();
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-projected-scroll-${Date.now()}`,
        });

        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await openDjvuInApp(session.page, djvuFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForDjvuLoaded(session.page, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await configureDjvuWheelMetricStart(session, DJVU_PROJECTED_SCROLL_START_PAGE);

        const samples = await collectDjvuProjectedScrollMetricSamples(session);
        const stableSamples = samples.slice(DJVU_PROJECTED_SCROLL_WARMUP_SAMPLES);
        const summary = summarizeDjvuWheelMetrics(stableSamples);
        const summaryDetail = JSON.stringify(summary);

        expect(summary.sampleCount, summaryDetail).toBeGreaterThan(600);
        expect(samples[0]?.currentPage ?? 0, summaryDetail).toBeGreaterThanOrEqual(DJVU_PROJECTED_SCROLL_START_PAGE - 1);
        expect(summary.maxVisiblePage, summaryDetail).toBeGreaterThanOrEqual(35);
        expect(samples.at(-1)!.scrollTop, summaryDetail).toBeGreaterThan(samples[0]!.scrollTop + 15_000);
        expect(summary.monotonicScrollViolations, summaryDetail).toBe(0);
        expect(summary.virtualSpacerCount, summaryDetail).toBe(0);
        expect(summary.virtualSpacerHeight, summaryDetail).toBe(0);
        expect(summary.maxScrollHeightDelta, summaryDetail).toBeLessThanOrEqual(2);
        expect(summary.maxSurfaceHeightDelta, summaryDetail).toBeLessThanOrEqual(2);
        expect(summary.maxMountedPages, summaryDetail).toBeLessThanOrEqual(40);
        expect(summary.rangeTransitions, summaryDetail).toBeGreaterThan(3);
        // This synthetic lane advances roughly one page per native-preview
        // startup interval. Require raster coverage for at least four of every
        // five sampled frames without pretending a two-process DjVu decoder
        // can make every newly exposed page synchronous.
        expect(summary.visibleImageZeroFrames, summaryDetail).toBeLessThanOrEqual(Math.ceil(summary.sampleCount * 0.2));
        expect(summary.maxVisibleGapPx, summaryDetail).toBeLessThanOrEqual(240);
        expect(stableSamples.filter((sample) => sample.visibleImageCount > 0).length, summaryDetail).toBeGreaterThanOrEqual(
            Math.floor(summary.sampleCount * 0.8),
        );
    }, 180_000);

    it('keeps high-zoom visible pages resident under pressure with PDF-equivalent page framing', async () => {
        let session = sessionFixture.getSession();
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-high-zoom-residency-${Date.now()}`,
        });

        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await openDjvuInApp(session.page, djvuFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForDjvuLoaded(session.page, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);

        await requireWorkspaceCommand(session.page, 'setCustomZoomFromDisplay', [DJVU_HIGH_ZOOM_REGRESSION_ZOOM]);
        const toolbar = await waitForWorkspaceToolbarSnapshot(
            session.page,
            {
                minEffectiveZoom: DJVU_HIGH_ZOOM_REGRESSION_ZOOM - 0.005,
                minTotalPages: 11,
            },
            {timeoutMs: 20_000},
        );
        const totalPages = toolbar.totalPages;
        expect(totalPages).toBeGreaterThan(10);
        const targetPage = Math.max(2, totalPages - 8);
        await requireWorkspaceCommand(session.page, 'handleGoToPage', [targetPage]);
        await waitForWorkspaceToolbarSnapshot(session.page, {currentPage: targetPage}, {timeoutMs: 30_000});
        await waitForFunctionInPage(
            session.page,
            () => {
                const surface = document.querySelector<HTMLElement>('[data-testid="document-page-source-viewer"]');
                const viewer = surface?.closest<HTMLElement>('[data-document-viewer-chassis-viewport]');
                if (!viewer) {
                    return false;
                }
                const viewerRect = viewer.getBoundingClientRect();
                const visiblePages = Array.from(viewer.querySelectorAll<HTMLElement>('[data-testid="document-page-source-page"]')).filter(
                    (page) => {
                        const rect = page.getBoundingClientRect();
                        return Math.min(rect.bottom, viewerRect.bottom) - Math.max(rect.top, viewerRect.top) > 8;
                    },
                );
                return (
                    visiblePages.length > 0 &&
                    visiblePages.every((page) => {
                        const image = page.querySelector<HTMLImageElement>(':scope > [data-testid="document-page-source-image"]');
                        return (
                            page.dataset.pageSourceVisual === 'fresh' &&
                            image?.complete &&
                            (image.naturalWidth ?? 0) > 0 &&
                            (image.naturalHeight ?? 0) > 0
                        );
                    })
                );
            },
            {timeout: 35_000},
        );

        const result = await session.page.evaluate(async (pressureDurationMs: number) => {
            type TPressureWindow = Window & {
                __getWorkspaceSurfaceBudgetForE2E?: () => {
                    effectiveMaxBytes: number;
                    leaseCount: number;
                    pressureLevel: string;
                    reservedBytes: number;
                    reservedBytesByCategory: Record<string, number>;
                };
                __setWorkspaceSurfacePressureForE2E?: (level: 'none' | 'critical') => void;
            };
            interface IContinuityFrame {
                imageCount: number;
                timeMs: number;
                visiblePages: Array<{
                    imageReady: boolean;
                    imageSource: string;
                    pageNumber: number;
                    visual: string;
                }>;
            }
            const probeWindow = window as TPressureWindow;
            if (!probeWindow.__setWorkspaceSurfacePressureForE2E) {
                throw new Error('Workspace surface pressure E2E hook is unavailable');
            }
            const surface = document.querySelector<HTMLElement>('[data-testid="document-page-source-viewer"]');
            const viewer = surface?.closest<HTMLElement>('[data-document-viewer-chassis-viewport]');
            if (!surface || !viewer) {
                throw new Error('DjVu viewer container was not found');
            }

            const shells = Array.from(viewer.querySelectorAll<HTMLElement>('[data-testid="document-page-source-page"]')).sort(
                (left, right) => Number(left.dataset.pageNumber) - Number(right.dataset.pageNumber),
            );
            let adjacentGapPx: number | null = null;
            for (let index = 1; index < shells.length; index += 1) {
                if (Number(shells[index]!.dataset.pageNumber) !== Number(shells[index - 1]!.dataset.pageNumber) + 1) {
                    continue;
                }
                adjacentGapPx = Math.round(shells[index]!.getBoundingClientRect().top - shells[index - 1]!.getBoundingClientRect().bottom);
                break;
            }
            const pageStyle = shells[0] ? window.getComputedStyle(shells[0]) : null;
            const expectedBackgroundProbe = document.createElement('div');
            expectedBackgroundProbe.style.background = 'var(--app-pdf-viewer-bg)';
            document.body.append(expectedBackgroundProbe);
            const expectedViewportBackground = window.getComputedStyle(expectedBackgroundProbe).backgroundColor;
            expectedBackgroundProbe.remove();
            const layout = {
                adjacentGapPx,
                pageBackground: pageStyle?.backgroundColor ?? '',
                pageBorderRadius: pageStyle?.borderRadius ?? '',
                pageShadow: pageStyle?.boxShadow ?? '',
                viewportBackground: window.getComputedStyle(viewer).backgroundColor,
                expectedViewportBackground,
            };

            const frames: IContinuityFrame[] = [];
            let active = true;
            const sample = () => {
                if (!active) {
                    return;
                }
                const viewerRect = viewer.getBoundingClientRect();
                const visiblePages = Array.from(viewer.querySelectorAll<HTMLElement>('[data-testid="document-page-source-page"]')).flatMap(
                    (page) => {
                        const rect = page.getBoundingClientRect();
                        if (Math.min(rect.bottom, viewerRect.bottom) - Math.max(rect.top, viewerRect.top) <= 8) {
                            return [];
                        }
                        const image = page.querySelector<HTMLImageElement>(':scope > [data-testid="document-page-source-image"]');
                        return [
                            {
                                imageReady: Boolean(image?.complete && (image.naturalWidth ?? 0) > 0 && (image.naturalHeight ?? 0) > 0),
                                imageSource: image?.currentSrc || image?.src || '',
                                pageNumber: Number(page.dataset.pageNumber),
                                visual: page.dataset.pageSourceVisual ?? '',
                            },
                        ];
                    },
                );
                frames.push({
                    imageCount: viewer.querySelectorAll('[data-testid="document-page-source-image"]').length,
                    timeMs: Math.round(performance.now()),
                    visiblePages,
                });
                window.requestAnimationFrame(sample);
            };

            const applyPressure = () => probeWindow.__setWorkspaceSurfacePressureForE2E?.('critical');
            window.requestAnimationFrame(sample);
            applyPressure();
            const pressureTimer = window.setInterval(applyPressure, 150);
            await new Promise((resolve) => setTimeout(resolve, pressureDurationMs));
            window.clearInterval(pressureTimer);
            active = false;
            const snapshot = probeWindow.__getWorkspaceSurfaceBudgetForE2E?.() ?? null;
            probeWindow.__setWorkspaceSurfacePressureForE2E('none');
            return {
                frames,
                layout,
                snapshot,
            };
        }, DJVU_HIGH_ZOOM_PRESSURE_DURATION_MS);

        const detail = JSON.stringify(result);
        expect(result.frames.length, detail).toBeGreaterThan(30);
        expect(
            result.frames.every((frame) => frame.visiblePages.length > 0),
            detail,
        ).toBe(true);
        expect(
            result.frames.every((frame) => frame.visiblePages.every((page) => page.visual === 'fresh' && page.imageReady)),
            detail,
        ).toBe(true);
        expect(Math.max(...result.frames.map((frame) => frame.imageCount)), detail).toBeLessThanOrEqual(5);

        const imageSourcesByPage = new Map<number, Set<string>>();
        for (const frame of result.frames) {
            for (const page of frame.visiblePages) {
                const sources = imageSourcesByPage.get(page.pageNumber) ?? new Set<string>();
                sources.add(page.imageSource);
                imageSourcesByPage.set(page.pageNumber, sources);
            }
        }
        expect(
            [...imageSourcesByPage.values()].every((sources) => sources.size === 1 && !sources.has('')),
            detail,
        ).toBe(true);
        expect(result.snapshot?.reservedBytesByCategory['djvu-preview'] ?? Number.POSITIVE_INFINITY, detail).toBeLessThan(
            512 * 1024 * 1024,
        );

        expect(result.layout.adjacentGapPx, detail).toBe(20);
        expect(result.layout.viewportBackground, detail).toBe(result.layout.expectedViewportBackground);
        expect(result.layout.pageBackground, detail).not.toBe('rgba(0, 0, 0, 0)');
        expect(result.layout.pageShadow, detail).not.toBe('none');
        expect(result.layout.pageBorderRadius, detail).not.toBe('0px');
    }, 150_000);

    it('contains and cancels the native DjVu conversion progress modal with Escape', async () => {
        let session = sessionFixture.getSession();
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }

        const destinationPath = resolve(process.cwd(), '.devkit', 'tmp', `djvu-conversion-modal-${Date.now()}.pdf`);
        mkdirSync(dirname(destinationPath), {recursive: true});
        onTestFinished(() => rm(destinationPath, {force: true}));

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-conversion-modal-${Date.now()}`,
            extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: destinationPath},
        });

        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await openDjvuInApp(session.page, djvuFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForFunctionInPage(
            session.page,
            () =>
                document.querySelector<HTMLElement>('.editor-pane.is-active .djvu-banner') !== null &&
                document.querySelector<HTMLElement>('.editor-pane.is-active [data-open-surface-phase]')?.dataset.openSurfacePhase ===
                    'ready',
            {timeout: DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS},
        );

        const cancelInitiator = await session.page.$('.djvu-banner button');
        expect(cancelInitiator).not.toBeNull();
        // A closing dialog's backdrop can still cover the banner.
        await clickAsUser(session.page, cancelInitiator!);
        await session.page.waitForSelector('[role="dialog"]', {visible: true});
        await clickEnabledDialogButton(session.page, 'Convert');

        const progressSelector = '.app-progress-overlay[role="dialog"]';
        try {
            await session.page.waitForSelector(progressSelector, {
                timeout: 30_000,
                visible: true,
            });
        } catch (error) {
            const state = await session.page.evaluate(() => ({
                overlays: Array.from(document.querySelectorAll<HTMLElement>('.app-progress-overlay')).map((element) => ({
                    display: getComputedStyle(element).display,
                    role: element.getAttribute('role'),
                })),
                dialogs: Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"]')).map((element) => ({
                    text: element.textContent?.trim().slice(0, 160),
                    visible: getComputedStyle(element).display !== 'none',
                })),
            }));
            throw new Error(`${error instanceof Error ? error.message : String(error)}; modal state: ${JSON.stringify(state)}`);
        }
        const modalState = await session.page.evaluate((selector) => {
            const overlay = document.querySelector<HTMLElement>(selector);
            overlay?.parentElement?.setAttribute('data-e2e-progress-overlay-parent', 'true');
            const siblings = overlay?.parentElement
                ? Array.from(overlay.parentElement.children).filter((element) => element !== overlay)
                : [];
            return {
                backgroundIsInert: siblings.length > 0 && siblings.every((element) => element instanceof HTMLElement && element.inert),
                focusInside: overlay?.contains(document.activeElement) ?? false,
            };
        }, progressSelector);
        expect(modalState.backgroundIsInert).toBe(true);
        expect(modalState.focusInside).toBe(true);
        // The convert prompt leaves while its conversion runs.
        await waitForFunctionInPage(
            session.page,
            () => document.querySelector('.editor-pane.is-active .djvu-banner')?.getClientRects().length === 0,
            {timeout: 5_000},
        );
        expect(await session.page.$(progressSelector)).not.toBeNull();
        await session.page.keyboard.press('Tab');
        expect(await session.page.evaluate((selector) => document.activeElement?.matches(`${selector} button`), progressSelector)).toBe(
            true,
        );
        await session.page.keyboard.down('Shift');
        await session.page.keyboard.press('Tab');
        await session.page.keyboard.up('Shift');
        expect(await session.page.evaluate((selector) => document.activeElement?.matches(`${selector} button`), progressSelector)).toBe(
            true,
        );
        await session.page.keyboard.press('Escape');
        await session.page.waitForSelector(progressSelector, {
            hidden: true,
            timeout: 30_000,
        });
        expect(
            await session.page.evaluate(() => {
                const parent = document.querySelector<HTMLElement>('[data-e2e-progress-overlay-parent]');
                return parent ? Array.from(parent.children).some((element) => element instanceof HTMLElement && element.inert) : false;
            }),
        ).toBe(false);
        expect(await session.page.$('.editor-pane.is-active .djvu-banner')).not.toBeNull();

        const successfulInitiator = await session.page.$('.djvu-banner button');
        expect(successfulInitiator).not.toBeNull();
        // A closing dialog's backdrop can still cover the banner.
        await clickAsUser(session.page, successfulInitiator!);
        await session.page.waitForSelector('[role="dialog"]', {visible: true});
        await clickEnabledDialogButton(session.page, 'Convert');
        await session.page.waitForSelector(progressSelector, {
            visible: true,
            timeout: 30_000,
        });
        await openPdfInApp(session.page, resolve(process.cwd(), 'tests', 'fixtures', 'electron', 'generated-text.pdf'), 30_000);
        await waitForFunctionInPage(
            session.page,
            (selector) => document.querySelector(selector) === null,
            {timeout: 30_000},
            progressSelector,
        );
        // The PDF opens in a new tab; the DjVu tab behind it keeps converting
        // and keeps its hidden convert prompt until it shows the result.
        const shownBannerSelector = '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .djvu-banner';
        await waitForFunctionInPage(
            session.page,
            (selector) => document.querySelector(selector) === null,
            {timeout: 30_000},
            shownBannerSelector,
        );
        const switchedDocument = await callWorkspaceCommand<Record<string, unknown>>(session.page, 'getAutomationStateSnapshot');
        expect(switchedDocument.value?.originalPath).toBe(resolve(process.cwd(), 'tests', 'fixtures', 'electron', 'generated-text.pdf'));
        expect(await session.page.$(progressSelector)).toBeNull();
        expect(await session.page.$(shownBannerSelector)).toBeNull();
        const switchedSnapshot = await getWorkspaceToolbarSnapshot(session.page);
        expect(switchedSnapshot?.hasPdf).toBe(true);
        expect(switchedSnapshot?.initialVisualReady).toBe(true);
    }, 120_000);

    it('keeps typing in the shown tab when a DjVu conversion finishes in a hidden tab', async () => {
        const deadlineAt = performance.now() + 150_000;
        const remainingMs = () => Math.max(1, deadlineAt - performance.now());
        let session = sessionFixture.getSession();
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }
        const destinationPath = resolve(process.cwd(), '.devkit', 'tmp', `djvu-conversion-hidden-${Date.now()}.pdf`);
        mkdirSync(dirname(destinationPath), {recursive: true});
        onTestFinished(() => rm(destinationPath, {force: true}));
        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-conversion-hidden-${Date.now()}`,
            extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: destinationPath},
        });
        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await openDjvuInApp(session.page, djvuFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForFunctionInPage(
            session.page,
            () =>
                document.querySelector<HTMLElement>('.editor-pane.is-active .djvu-banner') !== null &&
                document.querySelector<HTMLElement>('.editor-pane.is-active [data-open-surface-phase]')?.dataset.openSurfacePhase ===
                    'ready',
            {timeout: DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS},
        );
        const djvuTabId = await session.page.$eval(
            '.editor-pane.is-active .tab.is-active[data-tab-id]',
            (tab) => (tab as HTMLElement).dataset.tabId ?? '',
        );
        const initiator = await session.page.$('.djvu-banner button');
        expect(initiator).not.toBeNull();
        // A closing dialog's backdrop can still cover the banner.
        await clickAsUser(session.page, initiator!);
        await session.page.waitForSelector('[role="dialog"]', {visible: true});
        await clickEnabledDialogButton(session.page, 'Convert');
        await session.page.waitForSelector('.app-progress-overlay[role="dialog"]', {
            timeout: remainingMs(),
            visible: true,
        });

        // The PDF takes a new tab; the conversion goes on in the DjVu tab.
        await openPdfInApp(session.page, resolve(process.cwd(), 'tests', 'fixtures', 'electron', 'generated-text.pdf'), 30_000);
        const searchSelector = '.editor-pane.is-active .workspace-host[data-workspace-active="true"] input[aria-label="Search document"]';
        await session.page.keyboard.down('Control');
        await session.page.keyboard.press('f');
        await session.page.keyboard.up('Control');
        await waitForFunctionInPage(
            session.page,
            (selector) => document.activeElement === document.querySelector(selector),
            {timeout: 5_000},
            searchSelector,
        );

        // Keep typing through the moment the hidden tab finishes and shows its PDF.
        let typed = '';
        let typing = true;
        const typist = (async () => {
            while (typing) {
                const character = 'abcdefghij'[typed.length % 10]!;
                await session.page.keyboard.type(character);
                typed += character;
            }
        })();
        try {
            await expect.poll(() => existsSync(destinationPath), {timeout: remainingMs()}).toBe(true);
            await waitForFunctionInPage(
                session.page,
                (args: {tabId: string; label: string}) =>
                    document.querySelector(`.tab[data-tab-id="${CSS.escape(args.tabId)}"] .tab-label`)?.textContent?.trim() === args.label,
                {timeout: remainingMs()},
                {
                    tabId: djvuTabId,
                    label: basename(destinationPath),
                },
            );
            const typedAtCompletion = typed.length;
            await expect.poll(() => typed.length, {timeout: remainingMs()}).toBeGreaterThan(typedAtCompletion + 100);
        } finally {
            typing = false;
            await typist;
        }
        const search = await session.page.evaluate((selector) => {
            const input = document.querySelector<HTMLInputElement>(selector);
            return {
                focused: document.activeElement === input,
                value: input?.value ?? '',
            };
        }, searchSelector);
        expect({
            focused: search.focused,
            lostKeystrokes: typed.length - search.value.length,
        }).toEqual({
            focused: true,
            lostKeystrokes: 0,
        });
        expect(search.value).toBe(typed);
    }, 150_000);

    // Behavior contract T1: a conversion in the pane beside keeps its progress
    // to its own pane and takes no clicks or keys from the pane in use.
    it('keeps typing in the other pane while a DjVu conversion runs in a visible inactive pane', async () => {
        const deadlineAt = performance.now() + 150_000;
        const remainingMs = () => Math.max(1, deadlineAt - performance.now());
        let session = sessionFixture.getSession();
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }
        const destinationPath = resolve(process.cwd(), '.devkit', 'tmp', `djvu-conversion-inactive-pane-${Date.now()}.pdf`);
        mkdirSync(dirname(destinationPath), {recursive: true});
        onTestFinished(() => rm(destinationPath, {force: true}));
        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-conversion-inactive-pane-${Date.now()}`,
            extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: destinationPath},
        });
        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await openDjvuInApp(session.page, djvuFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForFunctionInPage(
            session.page,
            () =>
                document.querySelector<HTMLElement>('.editor-pane.is-active .djvu-banner') !== null &&
                document.querySelector<HTMLElement>('.editor-pane.is-active [data-open-surface-phase]')?.dataset.openSurfacePhase ===
                    'ready',
            {timeout: DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS},
        );
        const djvuPaneId = await session.page.$eval('.editor-pane.is-active', (pane) => (pane as HTMLElement).dataset.editorPaneId ?? '');
        const initiator = await session.page.$('.djvu-banner button');
        expect(initiator).not.toBeNull();
        // A closing dialog's backdrop can still cover the banner.
        await clickAsUser(session.page, initiator!);
        await session.page.waitForSelector('[role="dialog"]', {visible: true});
        await clickEnabledDialogButton(session.page, 'Convert');
        const progressSelector = `.editor-pane[data-editor-pane-id="${djvuPaneId}"] .app-progress-overlay`;
        await session.page.waitForSelector(progressSelector, {
            timeout: remainingMs(),
            visible: true,
        });

        // The PDF opens in a new pane beside the converting one; both stay visible.
        await openNewPane(session.page, 'right');
        await openPdfInApp(session.page, resolve(process.cwd(), 'tests', 'fixtures', 'electron', 'generated-text.pdf'), 30_000);
        const pdfPaneSelector = '.editor-pane.is-active';
        expect(await session.page.$eval(pdfPaneSelector, (pane) => (pane as HTMLElement).dataset.editorPaneId)).not.toBe(djvuPaneId);
        const viewerPoint = await session.page.$eval(
            `${pdfPaneSelector} .workspace-host[data-workspace-active="true"] .workspace-viewer-host`,
            (element) => {
                const rect = element.getBoundingClientRect();
                return {
                    x: rect.left + rect.width / 2,
                    y: rect.top + rect.height / 2,
                };
            },
        );
        await session.page.mouse.click(viewerPoint.x, viewerPoint.y);
        const readFocus = () =>
            session.page.evaluate(
                (selector: string) => ({
                    inProgressOverlay: document.querySelector(selector)?.contains(document.activeElement) ?? false,
                    progressShown: (document.querySelector(selector)?.getClientRects().length ?? 0) > 0,
                }),
                progressSelector,
            );
        const afterClick = await readFocus();
        const searchSelector = `${pdfPaneSelector} .workspace-host[data-workspace-active="true"] input[aria-label="Search document"]`;
        await session.page.keyboard.down('Control');
        await session.page.keyboard.press('f');
        await session.page.keyboard.up('Control');
        // Click the box once the sidebar has slid open. Mid-slide the box has
        // its full size but is still clipped, so its center hits the page.
        await waitForFunctionInPage(
            session.page,
            (selector: string) => {
                const sidebar = document.querySelector(selector)?.closest('.sidebar-wrapper:not(.is-closed)');
                return sidebar !== null && sidebar !== undefined && sidebar.getAnimations().length === 0;
            },
            {timeout: 5_000},
            searchSelector,
        );
        await clickAsUser(session.page, searchSelector);
        const searchClickFocused = await session.page.evaluate(
            (selector: string) => document.activeElement === document.querySelector(selector),
            searchSelector,
        );
        // Escape here belongs to the pane in use, not the conversion beside it.
        const convertingAtEscape = (await readFocus()).progressShown;
        await session.page.keyboard.press('Escape');

        // Keep typing through the end of the conversion beside.
        let typed = '';
        let typing = true;
        const typist = (async () => {
            while (typing) {
                const character = 'abcdefghij'[typed.length % 10]!;
                await session.page.keyboard.type(character);
                typed += character;
            }
        })();
        let typedWhileConverting = false;
        const readConversion = () =>
            session.page.evaluate(
                (args: {paneId: string; converted: boolean}) => {
                    if (args.converted) {
                        return 'converted';
                    }
                    return document
                        .querySelector(`.editor-pane[data-editor-pane-id="${CSS.escape(args.paneId)}"] .djvu-banner`)
                        ?.getClientRects().length
                        ? 'cancelled'
                        : 'running';
                },
                {
                    paneId: djvuPaneId,
                    converted: existsSync(destinationPath),
                },
            );
        let conversion = 'running';
        try {
            await expect
                .poll(
                    async () => {
                        conversion = await readConversion();
                        return conversion;
                    },
                    {timeout: remainingMs()},
                )
                .not.toBe('running');
            typedWhileConverting = typed.length > 0;
            if (conversion === 'converted') {
                // The converted PDF takes the converting pane's tab; its progress
                // stays there until that pane shows the PDF.
                await waitForFunctionInPage(
                    session.page,
                    (args: {paneId: string; label: string}) =>
                        document
                            .querySelector(`.editor-pane[data-editor-pane-id="${CSS.escape(args.paneId)}"] .tab-label`)
                            ?.textContent?.trim() === args.label,
                    {timeout: remainingMs()},
                    {
                        paneId: djvuPaneId,
                        label: basename(destinationPath),
                    },
                );
                const typedAtCompletion = typed.length;
                await expect.poll(() => typed.length, {timeout: remainingMs()}).toBeGreaterThan(typedAtCompletion + 100);
            }
        } finally {
            typing = false;
            await typist;
        }
        const search = await session.page.evaluate((selector: string) => {
            const input = document.querySelector<HTMLInputElement>(selector);
            return {
                focused: document.activeElement === input,
                value: input?.value ?? '',
            };
        }, searchSelector);
        expect({
            afterClick,
            conversion,
            convertingAtEscape,
            searchClickFocused,
            typedWhileConverting,
            focused: search.focused,
            lostKeystrokes: typed.length - search.value.length,
        }).toEqual({
            afterClick: {
                inProgressOverlay: false,
                progressShown: true,
            },
            conversion: 'converted',
            convertingAtEscape: true,
            searchClickFocused: true,
            typedWhileConverting: true,
            focused: true,
            lostKeystrokes: 0,
        });
        expect(search.value).toBe(typed);
        await waitForFunctionInPage(
            session.page,
            (args: {paneId: string; progressSelector: string}) =>
                document.querySelector(args.progressSelector) === null &&
                document.querySelector<HTMLElement>(
                    `.editor-pane[data-editor-pane-id="${CSS.escape(args.paneId)}"] [data-open-surface-phase]`,
                )?.dataset.openSurfacePhase === 'ready',
            {timeout: remainingMs()},
            {
                paneId: djvuPaneId,
                progressSelector,
            },
        );
    }, 150_000);

    // Converts the DjVu from its banner and returns once the converted PDF
    // shows its first page; focus must then sit on a live control there.
    async function convertDjvuAndExpectLiveFocus(sourcePath: string, slug: string, options: {minimumPageCount: number}) {
        const deadlineAt = performance.now() + 120_000;
        const remainingMs = () => Math.max(1, deadlineAt - performance.now());
        const completionFixture = await copyDjvuFixtureForMutation(
            {
                ...djvuFixture,
                path: sourcePath,
            },
            slug,
        );
        if (!completionFixture.path) {
            throw new Error(completionFixture.reason);
        }
        onTestFinished(() => rm(completionFixture.path!, {force: true}));
        const destinationPath = resolve(process.cwd(), '.devkit', 'tmp', `djvu-conversion-${slug}-${Date.now()}.pdf`);
        mkdirSync(dirname(destinationPath), {recursive: true});
        onTestFinished(() => rm(destinationPath, {force: true}));
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-conversion-${slug}-${Date.now()}`,
            extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: destinationPath},
        });
        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await openDjvuInApp(session.page, completionFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForFunctionInPage(
            session.page,
            () =>
                document.querySelector<HTMLElement>('.editor-pane.is-active .djvu-banner') !== null &&
                document.querySelector<HTMLElement>('.editor-pane.is-active [data-open-surface-phase]')?.dataset.openSurfacePhase ===
                    'ready',
            {timeout: DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS},
        );
        const shownPageCount = Number((await readToolbarPageIndicator(session.page)).totalPagesText?.replace(/\D+/gu, ''));
        expect(shownPageCount).toBeGreaterThanOrEqual(options.minimumPageCount);
        const initiator = await session.page.$('.djvu-banner button');
        expect(initiator).not.toBeNull();
        // A closing dialog's backdrop can still cover the banner.
        await clickAsUser(session.page, initiator!);
        await session.page.waitForSelector('[role="dialog"]', {visible: true});

        await clickEnabledDialogButton(session.page, 'Convert');
        const progressSelector = '.app-progress-overlay[role="dialog"]';
        await session.page.waitForSelector(progressSelector, {
            timeout: remainingMs(),
            visible: true,
        });
        // A long conversion must not spend the PDF open's budget: wait for its published output first.
        await expect.poll(() => existsSync(destinationPath), {timeout: remainingMs()}).toBe(true);
        await waitForFunctionInPage(
            session.page,
            () =>
                document.querySelector('.editor-pane.is-active .djvu-banner') === null &&
                document.querySelector('.app-progress-overlay[role="dialog"]') === null &&
                (() => {
                    const pane = document.querySelector<HTMLElement>('.editor-pane.is-active');
                    const viewer = pane?.querySelector<HTMLElement>('.workspace-host #pdf-viewer');
                    const page = viewer?.querySelector<HTMLElement>('.page_container[data-page="1"]');
                    const canvas = page?.querySelector<HTMLCanvasElement>('.page_canvas__render-layer canvas, .page_canvas canvas, canvas');
                    if (!viewer || !page || !canvas) {
                        return false;
                    }
                    const viewerRect = viewer.getBoundingClientRect();
                    const pageRect = page.getBoundingClientRect();
                    const visibleHeight = Math.min(pageRect.bottom, viewerRect.bottom) - Math.max(pageRect.top, viewerRect.top);
                    return (
                        visibleHeight > 8 &&
                        canvas.width > 0 &&
                        canvas.height > 0 &&
                        (page.classList.contains('page_container--rendered') ||
                            page.dataset.initialCanvasCommitted === 'true' ||
                            canvas.dataset.rendered === 'true')
                    );
                })(),
            {timeout: remainingMs()},
        );
        const convertedBytes = await readFile(destinationPath);
        expect(convertedBytes.subarray(0, 5).toString()).toBe('%PDF-');
        // The converted PDF keeps every page the viewer showed for the DjVu.
        expect((await PDFDocument.load(convertedBytes, {updateMetadata: false})).getPageCount()).toBe(shownPageCount);
        await waitForAnimationFrames(session.page, 2);
        expect(
            await session.page.evaluate(() => {
                const target = document.activeElement;
                if (!(target instanceof HTMLElement) || target === document.body) {
                    return {focus: target?.tagName ?? null};
                }
                return {
                    focus: 'control',
                    connected: target.isConnected,
                    enabled: !target.matches(':disabled'),
                    reachable: target.closest('[inert], [aria-hidden="true"]') === null,
                    visible: target.getClientRects().length > 0,
                };
            }),
        ).toEqual({
            focus: 'control',
            connected: true,
            enabled: true,
            reachable: true,
            visible: true,
        });
    }

    it('restores a valid focus target after native DjVu conversion completes', async () => {
        await convertDjvuAndExpectLiveFocus(djvuFixture.path!, 'completion', {minimumPageCount: 2});
    }, 120_000);

    // The overlay may return focus only once the converted PDF is shown: a
    // control picked while the PDF still loads, such as Next Page with no
    // page count yet, is disabled when its single page arrives (#924).
    it('returns focus to a live control after converting a single-page DjVu', async () => {
        await convertDjvuAndExpectLiveFocus(resolve('tests/fixtures/djvu/sources/layered.djvu'), 'single-page', {minimumPageCount: 1});
    }, 120_000);

    it('restores focus and presents the native error surface after DjVu conversion fails', async () => {
        let session = sessionFixture.getSession();
        const failureFixture = await copyDjvuFixtureForMutation(djvuFixture, 'failure');
        if (!failureFixture.path) {
            throw new Error(failureFixture.reason);
        }

        const corruptFixturePath = resolve(process.cwd(), '.devkit', 'tmp', `djvu-conversion-failure-${Date.now()}.djvu`);
        const destinationPath = resolve(process.cwd(), '.devkit', 'tmp', `djvu-conversion-failure-${Date.now()}.pdf`);
        mkdirSync(dirname(corruptFixturePath), {recursive: true});
        await copyFile(failureFixture.path, corruptFixturePath);
        onTestFinished(async () => {
            await Promise.all([
                rm(failureFixture.path!, {force: true}),
                rm(corruptFixturePath, {force: true}),
                rm(destinationPath, {force: true}),
            ]);
        });

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-conversion-failure-${Date.now()}`,
            extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: destinationPath},
        });

        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await openDjvuInApp(session.page, corruptFixturePath, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForFunctionInPage(
            session.page,
            () =>
                document.querySelector<HTMLElement>('.editor-pane.is-active .djvu-banner') !== null &&
                document.querySelector<HTMLElement>('.editor-pane.is-active [data-open-surface-phase]')?.dataset.openSurfacePhase ===
                    'ready',
            {timeout: DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS},
        );
        const failureInitiator = await session.page.$('.djvu-banner button');
        expect(failureInitiator).not.toBeNull();
        // A closing dialog's backdrop can still cover the banner.
        await clickAsUser(session.page, failureInitiator!);
        await session.page.waitForSelector('[role="dialog"]', {visible: true});
        await truncate(corruptFixturePath, 0);
        await waitForFunctionInPage(
            session.page,
            () =>
                Array.from(document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')).some(
                    (button) => button.textContent?.trim() === 'Convert' && !button.disabled,
                ),
            {timeout: 30_000},
        );
        const dialogButtons = await session.page.$$('[role="dialog"] button');
        let convertButton: (typeof dialogButtons)[number] | null = null;
        for (const button of dialogButtons) {
            if (await button.evaluate((element) => element.textContent?.trim() === 'Convert')) {
                convertButton = button;
                break;
            }
        }
        expect(convertButton).not.toBeNull();
        await clickAsUser(session.page, convertButton!);

        const progressSelector = '.app-progress-overlay[role="dialog"]';
        await session.page.waitForSelector(progressSelector, {
            timeout: 30_000,
            visible: true,
        });
        await session.page.waitForSelector(progressSelector, {
            hidden: true,
            timeout: 30_000,
        });
        await waitForFunctionInPage(
            session.page,
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('.app-toast')).some((toast) =>
                    toast.textContent?.includes('Conversion failed'),
                ),
            {timeout: 30_000},
        );
        await waitForFunctionInPage(
            session.page,
            () =>
                !Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"]')).some((dialog) => {
                    const style = window.getComputedStyle(dialog);
                    return style.display !== 'none' && style.visibility !== 'hidden' && dialog.getClientRects().length > 0;
                }),
            {timeout: 30_000},
        );
        expect(await session.page.$(progressSelector)).toBeNull();
        expect(await session.page.$('.editor-pane.is-active .djvu-banner')).not.toBeNull();
        const focusState = await session.page.evaluate(() => ({
            active:
                document.activeElement instanceof HTMLElement
                    ? {
                          className: document.activeElement.className,
                          id: document.activeElement.id,
                          text: document.activeElement.textContent?.trim(),
                          restoreTarget: document.activeElement.getAttribute('data-focus-restore'),
                      }
                    : null,
            bannerButtonCount: document.querySelectorAll('.djvu-banner button').length,
        }));
        expect(
            await session.page.evaluate(
                () =>
                    document.activeElement instanceof HTMLElement &&
                    document.activeElement.matches('[data-focus-restore="djvu-convert"]') &&
                    document.activeElement.isConnected,
            ),
            JSON.stringify(focusState),
        ).toBe(true);
        expect(await session.page.$('.app-toast')).not.toBeNull();
    }, 120_000);

    it('rotates the mounted page raster when view rotation changes at fixed zoom', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-view-rotation-raster-${Date.now()}`,
        });
        await session.page.setViewport({
            deviceScaleFactor: 1,
            height: 1_000,
            width: 1_200,
        });

        const fixturePath = resolve(process.cwd(), '.devkit', 'tmp', `viewer-view-rotation-${Date.now()}.pdf`);
        const pdfDocument = await PDFDocument.create();
        const page = pdfDocument.addPage([400, 600]);
        page.drawRectangle({
            x: 40,
            y: 460,
            width: 100,
            height: 100,
            color: rgb(1, 0, 0),
        });
        page.drawRectangle({
            x: 260,
            y: 40,
            width: 100,
            height: 100,
            color: rgb(0, 0, 1),
        });
        await mkdir(dirname(fixturePath), {recursive: true});
        await writeFile(fixturePath, await pdfDocument.save());
        onTestFinished(() => rm(fixturePath, {force: true}));

        await openPdfInApp(session.page, fixturePath, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForPdfLoaded(session.page, VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await requireWorkspaceCommand(session.page, 'handleActualSize');
        await waitForWorkspaceToolbarSnapshot(session.page, {zoomMode: 'custom'}, {timeoutMs: 10_000});
        await waitForFunctionInPage(
            session.page,
            () => {
                const canvas = document.querySelector<HTMLCanvasElement>(
                    '.editor-pane.is-active .page_container[data-page="1"] .page_canvas canvas',
                );
                return Boolean(canvas && canvas.width > 0 && canvas.height > 0);
            },
            {timeout: VIEWER_SMOKE_OPEN_TIMEOUT_MS},
        );

        const readRaster = () =>
            session.page.evaluate(() => {
                const canvas = document.querySelector<HTMLCanvasElement>(
                    '.editor-pane.is-active .page_container[data-page="1"] .page_canvas canvas',
                );
                const context = canvas?.getContext('2d', {willReadFrequently: true});
                if (!canvas || !context || canvas.width === 0 || canvas.height === 0) {
                    throw new Error('The asymmetric PDF page raster is not painted');
                }
                const pixels = context.getImageData(0, 0, canvas.width, canvas.height).data;
                const center = (matches: (red: number, green: number, blue: number) => boolean) => {
                    let count = 0;
                    let xTotal = 0;
                    let yTotal = 0;
                    for (let index = 0; index < pixels.length; index += 4) {
                        const red = pixels[index]!;
                        const green = pixels[index + 1]!;
                        const blue = pixels[index + 2]!;
                        if (!matches(red, green, blue)) {
                            continue;
                        }
                        const pixel = index / 4;
                        count += 1;
                        xTotal += pixel % canvas.width;
                        yTotal += Math.floor(pixel / canvas.width);
                    }
                    return {
                        count,
                        x: count ? xTotal / count / canvas.width : null,
                        y: count ? yTotal / count / canvas.height : null,
                    };
                };
                return {
                    height: canvas.height,
                    red: center((red, green, blue) => red > 200 && green < 80 && blue < 80),
                    width: canvas.width,
                    blue: center((red, green, blue) => blue > 200 && red < 80 && green < 80),
                };
            });
        const before = await readRaster();
        expect(before.red.count).toBeGreaterThan(100);
        expect(before.blue.count).toBeGreaterThan(100);
        expect(before.red.x).toBeLessThan(0.4);
        expect(before.blue.x).toBeGreaterThan(0.6);
        const zoomBefore = (await getWorkspaceToolbarSnapshot(session.page))?.effectiveZoom;

        // View > Rotate View Clockwise, as a person chooses it.
        await activateMenuItemAsUser(session.page, {id: 'rotate-view-clockwise'});
        await waitForFunctionInPage(
            session.page,
            () => {
                const pageElement = document.querySelector<HTMLElement>('.editor-pane.is-active .page_container[data-page="1"]');
                const bounds = pageElement?.getBoundingClientRect();
                return Boolean(bounds && bounds.width > bounds.height);
            },
            {timeout: 10_000},
        );
        await expect
            .poll(
                async () => {
                    const raster = await readRaster();
                    return raster.width > raster.height;
                },
                {timeout: 15_000},
            )
            .toBe(true);

        const after = await readRaster();
        expect(after.red.count).toBeGreaterThan(100);
        expect(after.blue.count).toBeGreaterThan(100);
        expect(after.red.x).toBeGreaterThan(0.6);
        expect(after.blue.x).toBeLessThan(0.4);
        expect((await getWorkspaceToolbarSnapshot(session.page))?.effectiveZoom).toBe(zoomBefore);
    }, 90_000);
});
