import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { promisify } from 'node:util';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import { describe, expect, it, onTestFinished } from 'vitest';
import { chmod, copyFile, mkdir, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { decodePng } from '@scripts/lib/raster-io-codec.mjs';
import { PDFDocument, StandardFonts } from 'pdf-lib';
import { existsSync, mkdirSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import {
    createAnnotatedLinkFixturePdf,
    createFixturePath,
    createLargeScannedFixturePdf,
    createMultiPageTextFixturePdf,
    createNonEmbeddedCjkSearchFixturePdf,
    NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY,
    readPdfAnnotationSummary,
    readPdfTextAnnotationRecords,
    resolveDjvuFixturePath,
    selectFixtureDescribe,
    copyProjectFixture,
} from '@tests/e2e/electron/helpers/fixtures';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';
import type { IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import {
    clickVisibleToolbarButton,
    ensureSidebarOpen,
    goToPageViaToolbar,
    openDjvuInApp,
    openDocumentSidebarTab,
    openPdfInApp,
    waitForPdfLoaded,
    waitForToolbarCurrentPage,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import {
    isToolbarPageVisible,
    readViewportPageObservation,
    waitForViewportQuiet,
} from '@tests/e2e/electron/helpers/viewportPageObservation';
import { waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import {
    callWorkspaceCommand,
    getWorkspaceToolbarSnapshot,
    waitForWorkspaceToolbarSnapshot,
} from '@tests/e2e/electron/helpers/workspaceExpose';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { createCanonicalTextBoxWithPointer } from '@tests/e2e/electron/helpers/viewerAnnotations';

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

const execFileAsync = promisify(execFile);
const VIEWER_SMOKE_OPEN_TIMEOUT_MS = 45_000;
const DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS = 90_000;
const DJVU_VIDEO_LIKE_VIEWPORT = {
    deviceScaleFactor: 1,
    height: 949,
    width: 1459,
};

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
        { timeout: 15_000 },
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
        { timeout: 15_000 },
    );
    const state = (await stateHandle.jsonValue()) as ICloseTabState;
    await stateHandle.dispose();
    return state;
}

const djvuFixture = resolveDjvuFixturePath();
const runDjvuSmokeOrSkip = selectFixtureDescribe(describe, djvuFixture);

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
        { timeout: VIEWER_SMOKE_OPEN_TIMEOUT_MS },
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
        viewer.dispatchEvent(new Event('scroll', { bubbles: true }));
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
        { timeout: 5_000 },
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
            { minEffectiveZoom: (toolbarBefore?.effectiveZoom ?? 0) + 0.005 },
            { timeoutMs: 10_000 },
        );
        await waitForFunctionInPage(
            session.page,
            (previousWidth: number) => {
                const pageElement = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active .workspace-host #pdf-viewer .page_container[data-page="1"]',
                );
                return Boolean(pageElement && pageElement.getBoundingClientRect().width > previousWidth + 5);
            },
            { timeout: 10_000 },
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

describe('Electron E2E - Viewer Smoke', () => {
    const sessionFixture = createElectronE2ESessionFixture({ sessionName: () => `e2e-viewer-smoke-${Date.now()}` });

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
                // Foreign links render in the viewer's read-only annotation
                // layer while the canonical EVB layer owns editable
                // annotations.
                return Boolean(
                    page?.querySelector(
                        '.annotation-layer .linkAnnotation a[data-href], ' + '.annotationLayer .linkAnnotation a[data-href]',
                    ),
                );
            },
            { timeout: VIEWER_SMOKE_OPEN_TIMEOUT_MS },
        );

        const rendererFailures: string[] = [];
        const isCloseCrash = (message: string) =>
            /RangeError|requirePageNumber|pageCount.?0|workspace-host|Document tab crashed|RENDERER_WORKSPACE_OPERATION_FAILED/iu.test(
                message,
            );
        const onConsole = (message: { type: () => string; text: () => string }) => {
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
                { timeout: 5_000 },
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
                { timeout: VIEWER_SMOKE_OPEN_TIMEOUT_MS },
            );
            expect(rendererFailures).toEqual([]);
        } finally {
            session.page.off('console', onConsole);
            session.page.off('pageerror', onPageError);
        }
    });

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
        const fixturePath = copyProjectFixture('scans/reckendorf-1895-scan-2-pages.pdf', `viewer-scan-cleanup-workspace-${Date.now()}.pdf`);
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
        await session.page.waitForSelector('[role="combobox"][aria-label="Output mode"]', { visible: true });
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
            { timeout: 10_000 },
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

        const readPreviewGeometry = (minimumMarginInsets?: { left: number; top: number; right: number; bottom: number }) => {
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
        const baselineGeometryHandle = await waitForFunctionInPage(session.page, readPreviewGeometry, { timeout: 60_000 });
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
        await clickAsUser(session.page, 'input[data-margin-side="all"]', { count: 3 });
        await session.page.type('input[data-margin-side="all"]', '25');
        await session.page.keyboard.press('Enter');
        const sweptGeometryHandle = await waitForFunctionInPage(
            session.page,
            readPreviewGeometry,
            { timeout: 60_000 },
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
        await session.page.waitForSelector('input[data-margin-side="topMm"]', { visible: true });
        expect(await session.page.$eval('[data-margins-link]', (button) => button.getAttribute('aria-checked'))).toBe('false');
        expect(await session.page.$$eval('input[data-margin-side]', (inputs) => inputs.length)).toBe(4);

        const documentTopMargin = await session.page.$eval('input[data-margin-side="topMm"]', (input) =>
            Number((input as HTMLInputElement).value),
        );
        await clickAsUser(session.page, '[data-settings-tab="pages"]');
        await clickAsUser(session.page, 'input[data-margin-side="topMm"]', { count: 3 });
        await session.page.type('input[data-margin-side="topMm"]', String(Math.max(0, documentTopMargin - 7)));
        await session.page.keyboard.press('Enter');
        await session.page.waitForSelector('[data-override-marker="margins"]', { visible: true });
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
            { timeout: 60_000 },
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
            { timeout: 10_000 },
        );
        await clickVisibleToolbarButton(session.page, 'More tools');
        await waitForFunctionInPage(
            session.page,
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).some((item) =>
                    (item.textContent ?? '').includes('Scan cleanup'),
                ),
            { timeout: 10_000 },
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
            { description: 'Scan cleanup overflow entry' },
        );
        await session.page.waitForSelector('.scan-cleanup-surface', {
            timeout: 10_000,
            visible: true,
        });

        const reentryState = await session.page.evaluate(() => ({ hasResult: document.querySelector('.preview-result-layer') !== null }));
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
            { timeout: 60_000 },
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
    });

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
            { timeout: 5_000 },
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
            { timeout: 5_000 },
        );
    });

    it('reaches later search matches through bounded next and previous windows', async () => {
        const session = await sessionFixture.restart({ clean: true });
        const evidence = resolve('.devkit/lane-a-1020', session.name);
        await mkdir(evidence, { recursive: true });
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
                    ? Array.from({ length: 70 }, (_, row) => `Inspection ${row + 1}: valve valve valve valve valve valve valve valve`)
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
            { timeout: 15_000 },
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
                { timeout: 15_000 },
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
                { timeout: 10_000 },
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
            await waitForFunctionInPage(session.page, (row: string) => Boolean(document.querySelector(row)), { timeout: 10_000 }, row);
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
        await session.page.screenshot({ path: join(evidence, 'later-match.png') });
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
            { timeout: 10_000 },
        );
        const searchInput = await session.page.$('.editor-pane.is-active [data-testid="document-sidebar"] .document-search-bar input');
        expect(searchInput).not.toBeNull();
        await searchInput!.type(NON_EMBEDDED_CJK_SEARCH_FIXTURE_QUERY);
        await clickAsUser(session.page, SIDEBAR_SEARCH_RUN_BUTTON);

        // The page's text relies on the predefined Adobe CJK CMaps built into
        // the Rust text engine. Without CMap decoding, the CJK page yields no
        // searchable text and search shows "No results found".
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
            { timeout: 30_000 },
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
});

// Each case restarts the app with a test-mode destination for a native save or
// print dialog, so these run under their own session instead of the shared one.
describe('Electron E2E - Document Output', () => {
    const sessionFixture = createElectronE2ESessionFixture({ sessionName: () => `e2e-document-output-${Date.now()}` });

    it('hands off the first dirty path-backed print without saving the original', async () => {
        const fixturePath = await createLargeScannedFixturePdf(`viewer-smoke-dirty-print-${Date.now()}.pdf`, 1, 17 * 1024 * 1024);
        const sourceChecksum = createHash('sha256')
            .update(await readFile(fixturePath))
            .digest('hex');
        const printDirectory = resolve(process.cwd(), '.devkit', 'tmp', `viewer-smoke-dirty-print-${Date.now()}`);
        const printedPath = join(printDirectory, 'printed.pdf');
        await mkdir(printDirectory, { recursive: true });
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
        await session.page.waitForSelector('.tab.is-dirty', { visible: true });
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
                { timeout: 30_000 },
            )
            .toEqual(expect.arrayContaining([expect.objectContaining({ contents: marker })]));
        expect(
            createHash('sha256')
                .update(await readFile(fixturePath))
                .digest('hex'),
        ).toBe(sourceChecksum);
        await session.page.waitForSelector('.tab.is-dirty', { visible: true });
    });

    it('prints a typed page range of a PDF through the print dialog', async () => {
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-smoke-print-range-${Date.now()}.pdf`, 4);
        const printDirectory = resolve(process.cwd(), '.devkit', 'tmp', `viewer-smoke-print-range-${Date.now()}`);
        const printedPath = join(printDirectory, 'printed.pdf');
        await mkdir(printDirectory, { recursive: true });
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
            { timeout: VIEWER_SMOKE_OPEN_TIMEOUT_MS },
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
                        return (await PDFDocument.load(await readFile(printedPath), { updateMetadata: false })).getPageCount();
                    } catch {
                        return null;
                    }
                },
                { timeout: 60_000 },
            )
            .toBe(2);
        const { stdout: printedText } = await execFileAsync(resolveExternalPdfOracle('pdftotext'), [printedPath, '-'], { timeout: 30_000 });
        const printedPages = printedText.split('\f').filter((pageText) => pageText.trim().length > 0);
        expect(printedPages).toHaveLength(2);
        expect(printedPages[0]).toContain('Page 1 sample text');
        expect(printedPages[1]).toContain('Page 3 sample text');
    });

    it('exports a page with a repaired cross-reference table as a decodable image', async () => {
        const fixturePath = await createMultiPageTextFixturePdf(`viewer-smoke-export-image-${Date.now()}.pdf`, 2);
        const fixtureBytes = await readFile(fixturePath);
        // qpdf reconstructs this readable source and reports warning-success (3).
        await writeFile(fixturePath, fixtureBytes.toString('latin1').replace(/startxref\s+\d+/u, 'startxref\n0'), 'latin1');
        const sourceBytes = await readFile(fixturePath);
        const exportDirectory = resolve(process.cwd(), '.devkit', 'tmp', `viewer-smoke-export-image-${Date.now()}`);
        await mkdir(exportDirectory, { recursive: true });
        onTestFinished(() =>
            rm(exportDirectory, {
                force: true,
                recursive: true,
            }),
        );
        let session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-viewer-smoke-export-image-${Date.now()}`,
            extraEnv: { EVB_E2E_SAVE_DIALOG_PATH: join(exportDirectory, 'exported.png') },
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
            await clickAsUser(session.page, thumbnail!, { button: 'right' });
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
            .poll(async () => (await readdir(exportDirectory)).filter((name) => name.endsWith('.png')), { timeout: 60_000 })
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
                    extraEnv: { EVB_E2E_SAVE_DIALOG_PATH: join(readOnlyDirectory, 'refused.png') },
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
                await mkdir(evidenceDirectory, { recursive: true });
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
    });
});

runDjvuSmokeOrSkip('Electron E2E - DjVu Viewer Smoke', () => {
    const sessionFixture = createElectronE2ESessionFixture({ sessionName: () => `e2e-djvu-viewer-smoke-${Date.now()}` });

    it('contains and cancels the native DjVu conversion progress modal with Escape', async () => {
        let session = sessionFixture.getSession();
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }

        const destinationPath = resolve(process.cwd(), '.devkit', 'tmp', `djvu-conversion-modal-${Date.now()}.pdf`);
        mkdirSync(dirname(destinationPath), { recursive: true });
        onTestFinished(() => rm(destinationPath, { force: true }));

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-djvu-conversion-modal-${Date.now()}`,
            extraEnv: { EVB_E2E_SAVE_DIALOG_PATH: destinationPath },
        });

        await session.page.setViewport(DJVU_VIDEO_LIKE_VIEWPORT);
        await openDjvuInApp(session.page, djvuFixture.path, DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS);
        await waitForFunctionInPage(
            session.page,
            () =>
                document.querySelector<HTMLElement>('.editor-pane.is-active .djvu-banner') !== null &&
                document.querySelector<HTMLElement>('.editor-pane.is-active [data-open-surface-phase]')?.dataset.openSurfacePhase ===
                    'ready',
            { timeout: DJVU_VIEWER_SMOKE_OPEN_TIMEOUT_MS },
        );

        const cancelInitiator = await session.page.$('.djvu-banner button');
        expect(cancelInitiator).not.toBeNull();
        // A closing dialog's backdrop can still cover the banner.
        await clickAsUser(session.page, cancelInitiator!);
        await session.page.waitForSelector('[role="dialog"]', { visible: true });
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
            { timeout: 5_000 },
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
        await session.page.waitForSelector('[role="dialog"]', { visible: true });
        await clickEnabledDialogButton(session.page, 'Convert');
        await session.page.waitForSelector(progressSelector, {
            visible: true,
            timeout: 30_000,
        });
        await openPdfInApp(session.page, resolve(process.cwd(), 'tests', 'fixtures', 'electron', 'generated-text.pdf'), 30_000);
        await waitForFunctionInPage(
            session.page,
            (selector) => document.querySelector(selector) === null,
            { timeout: 30_000 },
            progressSelector,
        );
        // The PDF opens in a new tab; the DjVu tab behind it keeps converting
        // and keeps its hidden convert prompt until it shows the result.
        const shownBannerSelector = '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .djvu-banner';
        await waitForFunctionInPage(
            session.page,
            (selector) => document.querySelector(selector) === null,
            { timeout: 30_000 },
            shownBannerSelector,
        );
        const switchedDocument = await callWorkspaceCommand<Record<string, unknown>>(session.page, 'getAutomationStateSnapshot');
        expect(switchedDocument.value?.originalPath).toBe(resolve(process.cwd(), 'tests', 'fixtures', 'electron', 'generated-text.pdf'));
        expect(await session.page.$(progressSelector)).toBeNull();
        expect(await session.page.$(shownBannerSelector)).toBeNull();
        const switchedSnapshot = await getWorkspaceToolbarSnapshot(session.page);
        expect(switchedSnapshot?.hasPdf).toBe(true);
        expect(switchedSnapshot?.initialVisualReady).toBe(true);
    });
});
