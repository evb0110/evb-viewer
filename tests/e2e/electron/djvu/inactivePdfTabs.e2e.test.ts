import type {IE2EWindow} from '@tests/e2e/electron/helpers/e2EWindow';
import {randomBytes} from 'node:crypto';
import {createServer} from 'node:net';
import {readFile, writeFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {describe, expect, it} from 'vitest';
import {createMultiPageTextFixturePdf, resolveDjvuFixturePath} from '@tests/e2e/electron/helpers/fixtures';
import {clickAsUser, clickFoundAsUser} from '@tests/e2e/electron/helpers/userInput';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import type {IElectronE2ESession} from '@tests/e2e/electron/helpers/startElectronE2ESession';
import {assertInactiveDocumentPressureReleased} from '@tests/e2e/electron/helpers/assertInactiveDocumentPressureReleased';
import {waitForWorkspaceToolbarSnapshot} from '@tests/e2e/electron/helpers/workspaceExpose';
import {waitForViewportQuiet} from '@tests/e2e/electron/helpers/viewportPageObservation';
import {observeRendererErrors, readRuntimeErrorReportDetails} from '@tests/e2e/electron/helpers/rendererErrorObservation';
import {requireDocumentRef} from '@contracts/documentRef';
import {
    clickVisibleToolbarButton,
    goToPageViaToolbar,
    getToolbarCurrentPage,
    openDjvuInApp,
    openDocumentSidebarTab,
    openPdfInApp,
    setRememberPlaceAsUser,
    setupScrollToPage,
    setTabMemoryPolicyForE2E,
    waitForPdfLoaded,
} from '@tests/e2e/electron/helpers/viewerCore';
import {
    activateWorkspaceTab as activateTab,
    createNewWorkspaceTab as createNewTab,
    openNewPane,
} from '@tests/e2e/electron/helpers/workspaceTabs';
import {expectSplitPaneCloseContinuity, runSplitPaneCloseContinuity} from '@tests/e2e/electron/helpers/splitPaneCloseContinuity';
import {
    installCommittedSurfaceSampler,
    markCommittedSurfaceInteractionCheckpoint,
    stopCommittedSurfaceSampler,
} from '@tests/e2e/electron/helpers/viewerCommittedSurfaceContract';

interface IWorkspaceHostPressure {
    index: number;
    active: boolean;
    visible: boolean;
    canvases: number;
    renderedPages: number;
    textSpans: number;
    searchHighlights: number;
    annotationLayers: number;
    annotationEditorLayers: number;
    freeTextEditors: number;
    noteWindows: number;
    popups: number;
}

interface IReadingPoint {
    page: number;
    offsetPx: number;
    offsetXPx: number;
    scrollTop: number;
}

// The page under the viewport centre and how far into it the centre sits.
function readReadingPointFromPage(): IReadingPoint | null {
    const viewport = document
        .querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]')
        ?.querySelector<HTMLElement>('[data-document-viewer-chassis-viewport], #pdf-viewer');
    if (!viewport) {
        return null;
    }
    const viewportRect = viewport.getBoundingClientRect();
    const centreY = viewportRect.top + viewport.clientHeight / 2;
    const centreX = viewportRect.left + viewport.clientWidth / 2;
    let reading: IReadingPoint | null = null;
    for (const container of viewport.querySelectorAll<HTMLElement>(
        '.page_container[data-page], .document-source-viewer__page[data-page-number]',
    )) {
        const rect = container.getBoundingClientRect();
        if (rect.top <= centreY && rect.bottom > centreY && rect.left <= centreX && rect.right > centreX) {
            reading = {
                page: Number(container.dataset.page ?? container.dataset.pageNumber),
                offsetPx: centreY - rect.top,
                offsetXPx: centreX - rect.left,
                scrollTop: viewport.scrollTop,
            };
        }
    }
    return reading;
}

async function readSettledReadingPoint(session: IElectronE2ESession) {
    await waitForViewportQuiet(session.page);
    const reading = await session.page.evaluate(readReadingPointFromPage);
    expect(reading, 'No page under the viewport centre').not.toBeNull();
    await session.page.waitForFunction(
        (page: number) => {
            const host = document.querySelector('.editor-pane.is-active .workspace-host[data-workspace-active="true"]');
            const image = host?.querySelector<HTMLImageElement>(
                `.document-source-viewer__page[data-page-number="${page}"] img[data-document-page-visual="committed"]`,
            );
            return Boolean(
                host?.querySelector(`.page_container--rendered[data-page="${page}"] canvas`) || (image?.complete && image.naturalWidth > 0),
            );
        },
        {timeout: 30_000},
        reading!.page,
    );
    await waitForViewportQuiet(session.page);
    return (await session.page.evaluate(readReadingPointFromPage))!;
}

interface IRightFileFlashProbeResult {
    flashCount: number;
}

interface IRightFileFlashProbe {
    finish: () => IRightFileFlashProbeResult;
}

function readHostPressureFromPage(): IWorkspaceHostPressure[] {
    const isVisible = (element: HTMLElement) => {
        const rect = element.getBoundingClientRect();
        const style = window.getComputedStyle(element);
        return (
            style.display !== 'none' &&
            style.visibility !== 'hidden' &&
            Number(style.opacity || '1') > 0 &&
            rect.width > 100 &&
            rect.height > 100
        );
    };

    return Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).map((host, index) => {
        const visible = isVisible(host);
        return {
            index,
            active: visible,
            visible,
            canvases: host.querySelectorAll('.page_canvas canvas').length,
            renderedPages: host.querySelectorAll('.page_container--rendered').length,
            textSpans: host.querySelectorAll('.text-layer span, .textLayer span').length,
            searchHighlights: host.querySelectorAll('.pdf-search-highlight, .pdf-search-highlight-current').length,
            annotationLayers: host.querySelectorAll('.annotationLayer, .annotation-layer').length,
            annotationEditorLayers: host.querySelectorAll('.annotationEditorLayer, .annotation-editor-layer').length,
            freeTextEditors: host.querySelectorAll('.freeTextEditor').length,
            noteWindows: host.querySelectorAll('.pdf-annotation-note-window, .note-window').length,
            popups: host.querySelectorAll(
                '.annotationLayer .popup, .annotation-layer .popup, .pdf-annotation-comment-popup, #commentPopup, #commentManagerDialog',
            ).length,
        };
    });
}

async function waitForInactiveHostsToReleaseRenderedPages(session: IElectronE2ESession) {
    await session.page.waitForFunction(
        () => {
            const isVisible = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return (
                    style.display !== 'none' &&
                    style.visibility !== 'hidden' &&
                    Number(style.opacity || '1') > 0 &&
                    rect.width > 100 &&
                    rect.height > 100
                );
            };
            const pressures = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).map((host) => {
                const visible = isVisible(host);
                return {
                    active: visible,
                    canvases: host.querySelectorAll('.page_canvas canvas').length,
                    renderedPages: host.querySelectorAll('.page_container--rendered').length,
                    textSpans: host.querySelectorAll('.text-layer span, .textLayer span').length,
                    searchHighlights: host.querySelectorAll('.pdf-search-highlight, .pdf-search-highlight-current').length,
                    annotationLayers: host.querySelectorAll('.annotationLayer, .annotation-layer').length,
                    annotationEditorLayers: host.querySelectorAll('.annotationEditorLayer, .annotation-editor-layer').length,
                    freeTextEditors: host.querySelectorAll('.freeTextEditor').length,
                    noteWindows: host.querySelectorAll('.pdf-annotation-note-window, .note-window').length,
                    popups: host.querySelectorAll(
                        '.annotationLayer .popup, .annotation-layer .popup, .pdf-annotation-comment-popup, #commentPopup, #commentManagerDialog',
                    ).length,
                };
            });
            return (
                pressures.some((host) => host.active && host.canvases > 0 && host.renderedPages > 0) &&
                pressures
                    .filter((host) => !host.active)
                    .every(
                        (host) =>
                            host.canvases === 0 &&
                            host.renderedPages === 0 &&
                            host.textSpans === 0 &&
                            host.searchHighlights === 0 &&
                            host.annotationLayers === 0 &&
                            host.annotationEditorLayers === 0 &&
                            host.freeTextEditors === 0 &&
                            host.noteWindows === 0 &&
                            host.popups === 0,
                    )
            );
        },
        {timeout: 30_000},
    );
}

async function waitForVisibleRenderedPdfHosts(session: IElectronE2ESession, expectedCount: number) {
    await session.page.waitForFunction(
        (expected: number) => {
            const isVisible = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return (
                    style.display !== 'none' &&
                    style.visibility !== 'hidden' &&
                    Number(style.opacity || '1') > 0 &&
                    rect.width > 100 &&
                    rect.height > 100
                );
            };

            return (
                Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter(
                    (host) => isVisible(host) && host.querySelectorAll('.page_container--rendered').length > 0,
                ).length >= expected
            );
        },
        {timeout: 30_000},
        expectedCount,
    );
}

describe('Electron E2E - Inactive PDF Tabs', () => {
    let firstFixturePath = '';
    let secondFixturePath = '';

    const sessionFixture = createElectronE2ESessionFixture({sessionName: () => `e2e-inactive-pdf-tabs-${Date.now()}`});

    it('reopens a PDF tab after changing the app language in Settings', async () => {
        const session = sessionFixture.getSession();
        await setTabMemoryPolicyForE2E(session.page, 'aggressive');
        const pdfPath = await createMultiPageTextFixturePdf(`tab-reopen-language-${Date.now()}.pdf`, 1);
        await openPdfInApp(session.page, pdfPath);
        await waitForPdfLoaded(session.page);

        const documentTabId = await session.page.$eval(
            '.tab-list .tab.is-active[data-tab-id]',
            (element) => (element as HTMLElement).dataset.tabId,
        );
        expect(documentTabId).toBeTruthy();
        const errorObserver = await observeRendererErrors(session.page);
        try {
            const clickVisible = async (selector: string, text: string | null = null) => {
                const point = await session.page.evaluate(
                    (targetSelector: string, targetText: string | null) => {
                        const target = Array.from(document.querySelectorAll<HTMLElement>(targetSelector)).find((element) => {
                            const rect = element.getBoundingClientRect();
                            const style = window.getComputedStyle(element);
                            return (
                                rect.width > 2 &&
                                rect.height > 2 &&
                                style.display !== 'none' &&
                                style.visibility !== 'hidden' &&
                                (targetText === null || element.innerText.trim() === targetText)
                            );
                        });
                        const rect = target?.getBoundingClientRect();
                        return rect
                            ? {
                                  x: rect.x + rect.width / 2,
                                  y: rect.y + rect.height / 2,
                              }
                            : null;
                    },
                    selector,
                    text,
                );
                expect(point, `Visible ${selector}${text ? ` with text ${text}` : ''}`).toBeTruthy();
                await session.page.mouse.click(point!.x, point!.y);
            };

            await clickVisible('button[aria-label="Settings"]');
            await session.page.waitForSelector('.settings-section');
            await clickVisible('.settings-section button', 'English');
            await clickVisible('[role="option"]', 'Русский');
            await session.page.waitForFunction(() => document.documentElement.lang.startsWith('ru'));
            await clickVisible(`.tab-list .tab[data-tab-id="${documentTabId!}"]`);

            const renderedAgain = await session.page
                .waitForFunction(
                    () => {
                        const host = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
                        const rect = host?.getBoundingClientRect();
                        const style = host ? window.getComputedStyle(host) : null;
                        const page = host?.querySelector<HTMLElement>('.page_container--rendered');
                        const pageRect = page?.getBoundingClientRect();
                        const text = host?.querySelector<HTMLElement>('.textLayer')?.innerText ?? '';
                        return Boolean(
                            host &&
                            rect &&
                            rect.width > 100 &&
                            rect.height > 100 &&
                            style?.display !== 'none' &&
                            style?.visibility !== 'hidden' &&
                            page &&
                            pageRect &&
                            pageRect.width > 100 &&
                            pageRect.height > 100 &&
                            text.includes('E2E Multi Page Fixture 1/1'),
                        );
                    },
                    {timeout: 15_000},
                )
                .then(() => true)
                .catch(() => false);
            const report = await errorObserver.collect();
            const runtimeReports = await readRuntimeErrorReportDetails(session.page);
            const activeTabLabel = await session.page.$eval(
                '.tab-list .tab.is-active',
                (element) => (element as HTMLElement).getAttribute('aria-label') ?? '',
            );
            expect(renderedAgain, `PDF did not render again after tab activation. Errors: ${JSON.stringify(report)}`).toBe(true);
            expect(runtimeReports, `Runtime error report shown: ${JSON.stringify(runtimeReports)}`).toHaveLength(0);
            expect(activeTabLabel).toContain(pdfPath.split(/[\\/]/).pop() ?? '');
            expect(report.pageErrors).toHaveLength(0);
            expect(report.unhandledRejections).toHaveLength(0);
        } finally {
            errorObserver.dispose();
        }
    });

    it('releases rendered page resources from hidden PDF tabs and restores them on activation', async () => {
        const session = sessionFixture.getSession();

        await setTabMemoryPolicyForE2E(session.page, 'aggressive');
        firstFixturePath = await createMultiPageTextFixturePdf(`inactive-tabs-first-${Date.now()}.pdf`, 3);
        secondFixturePath = await createMultiPageTextFixturePdf(`inactive-tabs-second-${Date.now()}.pdf`, 3);
        await openPdfInApp(session.page, firstFixturePath);
        await waitForPdfLoaded(session.page);
        await setupScrollToPage(session.page, 3);
        expect(await getToolbarCurrentPage(session.page)).toBe(3);
        await createNewTab(session);
        await openPdfInApp(session.page, secondFixturePath);
        await waitForPdfLoaded(session.page);
        await setupScrollToPage(session.page, 2);
        expect(await getToolbarCurrentPage(session.page)).toBe(2);

        await waitForInactiveHostsToReleaseRenderedPages(session);
        const afterSecondOpen = await session.page.evaluate(readHostPressureFromPage);
        expect(afterSecondOpen.length).toBeGreaterThanOrEqual(1);
        expect(afterSecondOpen.length).toBeLessThanOrEqual(2);
        expect(afterSecondOpen.filter((host) => host.active)).toHaveLength(1);
        expect(afterSecondOpen.filter((host) => !host.active).every((host) => host.canvases === 0)).toBe(true);
        expect(afterSecondOpen.filter((host) => !host.active).every((host) => host.renderedPages === 0)).toBe(true);

        await activateTab(session, 0);
        await waitForPdfLoaded(session.page);
        await waitForInactiveHostsToReleaseRenderedPages(session);

        const afterFirstReactivation = await session.page.evaluate(readHostPressureFromPage);
        const activeAfterFirstReactivation = afterFirstReactivation.find((host) => host.active);
        expect(activeAfterFirstReactivation?.renderedPages).toBeGreaterThan(0);
        expect(afterFirstReactivation.filter((host) => !host.active).every((host) => host.canvases === 0)).toBe(true);
        expect(afterFirstReactivation.filter((host) => !host.active).every((host) => host.renderedPages === 0)).toBe(true);

        await activateTab(session, 1);
        await waitForPdfLoaded(session.page);
        await waitForInactiveHostsToReleaseRenderedPages(session);

        const afterSecondReactivation = await session.page.evaluate(readHostPressureFromPage);
        const activeAfterSecondReactivation = afterSecondReactivation.find((host) => host.active);
        expect(afterSecondReactivation.filter((host) => !host.active).every((host) => host.canvases === 0)).toBe(true);
        expect(afterSecondReactivation.filter((host) => !host.active).every((host) => host.renderedPages === 0)).toBe(true);
        expect(activeAfterSecondReactivation?.renderedPages).toBeGreaterThan(0);
    });

    // A cold tab unmounts its view. Switching between cold tabs must not keep the
    // unmounted views, with their pages and text layers, alive in the renderer.
    it('lets the views of cold PDF tabs go as the reader switches between them', async () => {
        const session = sessionFixture.getSession();
        await setTabMemoryPolicyForE2E(session.page, 'aggressive');
        for (const [index, pageCount] of [3, 4].entries()) {
            if (index > 0) {
                await createNewTab(session);
            }
            await openPdfInApp(session.page, await createMultiPageTextFixturePdf(`cold-tab-views-${index}-${Date.now()}.pdf`, pageCount));
            await waitForPdfLoaded(session.page);
        }
        const switchTabs = async (count: number) => {
            for (let switchIndex = 0; switchIndex < count; switchIndex += 1) {
                await activateTab(session, switchIndex % 2);
                await waitForPdfLoaded(session.page);
                await waitForInactiveHostsToReleaseRenderedPages(session);
            }
        };
        const countRetainedUnmountedViews = async () => {
            const cdp = await session.page.createCDPSession();
            try {
                await cdp.send('HeapProfiler.collectGarbage');
                const {detachedNodes} = await cdp.send('DOM.getDetachedDomNodes');
                return detachedNodes.filter(({treeNode}) => {
                    const attributes = treeNode.attributes ?? [];
                    const classIndex = attributes.indexOf('class');
                    return classIndex >= 0 && attributes[classIndex + 1]!.split(/\s+/u).includes('workspace-host');
                }).length;
            } finally {
                await cdp.detach();
            }
        };

        await switchTabs(4);
        const settled = await countRetainedUnmountedViews();
        await switchTabs(8);

        expect(await countRetainedUnmountedViews()).toBeLessThanOrEqual(settled);
    });

    it.each([
        {
            format: 'PDF',
            policy: 'conservative',
            zoom: 'Fit Width',
            zoomInSteps: 0,
        },
        {
            format: 'PDF',
            policy: 'conservative',
            zoom: 'a custom zoom',
            zoomInSteps: 2,
        },
        ...(['PDF', 'DjVu'] as const).flatMap(
            (format) =>
                [
                    {
                        format,
                        policy: 'aggressive',
                        zoom: 'Fit Width',
                        zoomInSteps: 0,
                    },
                    {
                        format,
                        policy: 'aggressive',
                        zoom: 'a custom zoom',
                        zoomInSteps: 2,
                    },
                ] as const,
        ),
    ] as const)(
        'keeps the $format reading point at $zoom under $policy tab policy',
        async ({format, policy, zoomInSteps}) => {
            const session = sessionFixture.getSession();
            await setTabMemoryPolicyForE2E(session.page, policy);
            if (format === 'PDF') {
                const pdfPath = await createMultiPageTextFixturePdf(`tab-reading-point-${Date.now()}.pdf`, 30);
                await openPdfInApp(session.page, pdfPath);
                await waitForPdfLoaded(session.page);
            } else {
                const djvu = resolveDjvuFixturePath();
                if (!djvu.path) {
                    throw new Error(djvu.reason);
                }
                await openDjvuInApp(session.page, djvu.path, 120_000);
            }
            const documentTabId = await session.page.$eval(
                '.tab-list .tab.is-active[data-tab-id]',
                (element) => (element as HTMLElement).dataset.tabId!,
            );
            for (let step = 0; step < zoomInSteps; step += 1) {
                await clickVisibleToolbarButton(session.page, 'Zoom In');
                await waitForViewportQuiet(session.page);
            }
            await goToPageViaToolbar(session.page, 12);
            const pageTop = await readSettledReadingPoint(session);
            // The reader then scrolls into the page, so the place is not a page top.
            const viewportRect = await session.page.$eval(
                '.editor-pane.is-active .workspace-host[data-workspace-active="true"] [data-document-viewer-chassis-viewport]',
                (element) => element.getBoundingClientRect().toJSON() as DOMRect,
            );
            await session.page.mouse.move(viewportRect.x + viewportRect.width / 2, viewportRect.y + viewportRect.height / 2);
            await session.page.mouse.wheel({deltaY: 230});
            const before = await readSettledReadingPoint(session);
            expect(Math.round(before.scrollTop - pageTop.scrollTop)).toBe(230);
            const documentHost = await session.page.$(`.workspace-host[data-workspace-tab-id="${documentTabId}"]`);

            await createNewTab(session);
            if (policy === 'aggressive') {
                await session.page.waitForFunction(
                    (tabId: string) => document.querySelector(`.workspace-host[data-workspace-tab-id="${tabId}"]`) === null,
                    {timeout: 10_000},
                    documentTabId,
                );
                expect(await documentHost!.evaluate((host) => host.isConnected)).toBe(false);
            }
            await clickAsUser(session.page, `.tab-list .tab[data-tab-id="${documentTabId}"]`);
            await waitForWorkspaceToolbarSnapshot(session.page, {currentPage: 12});
            const after = await readSettledReadingPoint(session);

            if (policy === 'conservative') {
                expect(await documentHost!.evaluate((host) => host.isConnected), 'The warm PDF tab was reclaimed').toBe(true);
            }
            // T1 and R3: the tab shows the same document point where it was left.
            const detail = JSON.stringify({
                before,
                after,
            });
            expect(after.page, detail).toBe(before.page);
            expect(Math.abs(after.offsetPx - before.offsetPx), detail).toBeLessThanOrEqual(1);
            expect(Math.abs(after.offsetXPx - before.offsetXPx), detail).toBeLessThanOrEqual(1);
        },
        120_000,
    );

    // T1 and R3: a page top reached from the toolbar stays where it was after
    // another tab, with the Pages panel open and an earlier page rotated.
    it('keeps a toolbar page-top place on a PDF tab with a rotated earlier page', async () => {
        const session = sessionFixture.getSession();
        const pdfPath = await createMultiPageTextFixturePdf(`tab-rotated-place-${Date.now()}.pdf`, 40);
        const otherPath = await createMultiPageTextFixturePdf(`tab-rotated-other-${Date.now()}.pdf`, 20);
        await openPdfInApp(session.page, pdfPath);
        await waitForPdfLoaded(session.page);
        await openDocumentSidebarTab(session.page, 'Pages');
        await clickAsUser(session.page, '.editor-pane.is-active .pdf-thumbnails [data-thumbnail-page="2"]', {button: 'right'});
        await clickFoundAsUser(
            session.page,
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(
                    (item) => item.textContent?.trim() === 'Rotate Clockwise' && item.getBoundingClientRect().width > 0,
                ),
            null,
            {description: 'Rotate Clockwise'},
        );
        await session.page.waitForSelector('.tab.is-active.is-dirty');
        await goToPageViaToolbar(session.page, 17);
        const before = await readSettledReadingPoint(session);

        await createNewTab(session);
        await openPdfInApp(session.page, otherPath);
        await waitForPdfLoaded(session.page);
        await goToPageViaToolbar(session.page, 6);
        await activateTab(session, 0);
        await waitForWorkspaceToolbarSnapshot(session.page, {currentPage: 17});
        const after = await readSettledReadingPoint(session);
        const detail = JSON.stringify({
            before,
            after,
        });
        expect(after.page, detail).toBe(17);
        expect(Math.abs(after.offsetPx - before.offsetPx), detail).toBeLessThanOrEqual(1);
    }, 120_000);

    it('keeps every visible split-pane document rendered while releasing hidden resources', async () => {
        const session = sessionFixture.getSession();

        await setTabMemoryPolicyForE2E(session.page, 'aggressive');
        const splitPrimaryFixturePath = await createMultiPageTextFixturePdf(`inactive-tabs-split-primary-${Date.now()}.pdf`, 3);
        const splitHiddenFixturePath = await createMultiPageTextFixturePdf(`inactive-tabs-split-hidden-${Date.now()}.pdf`, 3);
        await openPdfInApp(session.page, splitPrimaryFixturePath);
        await waitForPdfLoaded(session.page);
        await createNewTab(session);
        await openPdfInApp(session.page, splitHiddenFixturePath);
        await waitForPdfLoaded(session.page);

        await activateTab(session, 0);
        await waitForPdfLoaded(session.page);
        await openNewPane(session.page, 'right');
        await openPdfInApp(session.page, splitPrimaryFixturePath);
        await waitForPdfLoaded(session.page);
        await waitForVisibleRenderedPdfHosts(session, 2);

        await activateTab(session, 0);
        await waitForPdfLoaded(session.page);
        await waitForInactiveHostsToReleaseRenderedPages(session);
        const pressure = await assertInactiveDocumentPressureReleased(session.page);

        expect(pressure.filter((host) => host.active).length).toBeGreaterThanOrEqual(2);
        expect(pressure.filter((host) => host.active).every((host) => host.renderedPages > 0)).toBe(true);
    });

    it('keeps the rendered right PDF visible while activating scan cleanup on the left', async () => {
        const session = sessionFixture.getSession();
        expect(session).toBeTruthy();

        await session.page.setViewport({
            deviceScaleFactor: 2,
            height: 982,
            width: 1_512,
        });
        const sourcePath = await createMultiPageTextFixturePdf(`split-activation-source-${Date.now()}.pdf`, 6);
        const cleanedPath = await createMultiPageTextFixturePdf(`split-activation-cleaned-${Date.now()}.pdf`, 1);
        await openPdfInApp(session.page, sourcePath, 90_000);
        await waitForPdfLoaded(session.page, 90_000);
        await clickVisibleToolbarButton(session.page, 'Scan cleanup');
        await session.page.waitForSelector('.scan-cleanup-surface', {
            timeout: 30_000,
            visible: true,
        });

        await openNewPane(session.page, 'right');
        await openPdfInApp(session.page, cleanedPath, 90_000);
        await waitForPdfLoaded(session.page, 90_000);
        await session.page.waitForFunction(
            () => {
                const panes = Array.from(document.querySelectorAll<HTMLElement>('.editor-pane'));
                return (
                    panes.length === 2 &&
                    panes[0]?.querySelector('.scan-cleanup-surface') !== null &&
                    panes[1]?.querySelector('.page_container--rendered canvas') !== null &&
                    panes[1]?.classList.contains('is-active') === true
                );
            },
            {timeout: 30_000},
        );

        await session.page.evaluate(() => {
            const rightPane = document.querySelectorAll<HTMLElement>('.editor-pane')[1];
            if (!rightPane) {
                throw new Error('Right editor pane is unavailable');
            }
            const state = {
                flashCount: 0,
                stopped: false,
            };
            const sample = () => {
                const page = rightPane.querySelector<HTMLElement>('.page_container');
                const viewport = rightPane.querySelector<HTMLElement>('#pdf-viewer')?.getBoundingClientRect();
                if (!page || !viewport) {
                    return;
                }
                // The fling backdrop keeps transparent skeleton shells mounted
                // behind the pages, so only a painted skeleton on screen counts.
                const flashed = Array.from(rightPane.querySelectorAll<HTMLElement>('.document-page-skeleton')).some((skeleton) => {
                    const bounds = skeleton.getBoundingClientRect();
                    return (
                        skeleton.checkVisibility({
                            opacityProperty: true,
                            visibilityProperty: true,
                        }) &&
                        bounds.width > 0 &&
                        bounds.height > 0 &&
                        bounds.bottom > viewport.top &&
                        bounds.top < viewport.bottom &&
                        bounds.right > viewport.left &&
                        bounds.left < viewport.right
                    );
                });
                if (flashed) {
                    state.flashCount += 1;
                }
            };
            const observer = new MutationObserver(sample);
            observer.observe(rightPane, {
                attributes: true,
                childList: true,
                subtree: true,
            });
            const sampleFrame = () => {
                sample();
                if (!state.stopped) {
                    requestAnimationFrame(sampleFrame);
                }
            };
            requestAnimationFrame(sampleFrame);
            const finish = () => {
                state.stopped = true;
                observer.disconnect();
                sample();
                return state;
            };
            Object.assign(window, {__rightFileFlashProbe: {finish}});
        });

        await clickAsUser(session.page, '.editor-pane:not(.is-active) .scan-cleanup-surface');
        await new Promise((resolve) => setTimeout(resolve, 1_500));
        const result = await session.page.evaluate(() => {
            if (!('__rightFileFlashProbe' in window)) {
                throw new Error('Right file flash probe is unavailable');
            }
            const probe = window.__rightFileFlashProbe as IRightFileFlashProbe;
            return probe.finish();
        });

        // The already-rendered right PDF never exposes a skeleton flash while
        // a sibling Scan Cleanup pane activates.
        expect(result.flashCount).toBe(0);
    }, 180_000);

    it('keeps the exact PDF pane, tab, document surface, and viewport anchor while closing an empty split', async () => {
        let session = sessionFixture.getSession();

        session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-pdf-empty-split-continuity-${Date.now()}`,
        });

        const fixturePath = await createMultiPageTextFixturePdf(`pdf-empty-split-continuity-${Date.now()}.pdf`, 8);
        await openPdfInApp(session.page, fixturePath);
        await waitForPdfLoaded(session.page);
        await goToPageViaToolbar(session.page, 4);
        await waitForWorkspaceToolbarSnapshot(session.page, {currentPage: 4});
        expect(await getToolbarCurrentPage(session.page)).toBe(4);

        const continuity = await runSplitPaneCloseContinuity(session, {
            documentKind: 'pdf',
            expectedPageNumber: 4,
        });
        expectSplitPaneCloseContinuity(continuity);
    }, 120_000);

    it('restores a cold PDF tab at its page through one page-shaped skeleton', async () => {
        const session = await sessionFixture.restart({clean: true});
        await setTabMemoryPolicyForE2E(session.page, 'aggressive');
        const restoredPath = await createMultiPageTextFixturePdf(`cold-tab-restore-${Date.now()}.pdf`, 8);
        const otherPath = await createMultiPageTextFixturePdf(`cold-tab-other-${Date.now()}.pdf`, 2);
        await openPdfInApp(session.page, restoredPath);
        await waitForPdfLoaded(session.page);
        await goToPageViaToolbar(session.page, 5);
        await openPdfInApp(session.page, otherPath);
        await waitForPdfLoaded(session.page);
        // The memory policy keeps no inactive viewer, so the first tab is cold:
        // its workspace is unmounted and its document released.
        await session.page.waitForFunction(() => document.querySelectorAll('.workspace-host').length === 1, {timeout: 30_000});

        await installCommittedSurfaceSampler(session.page);
        await markCommittedSurfaceInteractionCheckpoint(session.page, 'restore');
        const tabPoint = await session.page.evaluate(() => {
            const rect = document.querySelectorAll<HTMLElement>('.tab-list .tab[data-tab-id]')[0]?.getBoundingClientRect();
            return rect
                ? {
                      x: rect.left + rect.width / 2,
                      y: rect.top + rect.height / 2,
                  }
                : null;
        });
        expect(tabPoint).not.toBeNull();
        await session.page.mouse.click(tabPoint!.x, tabPoint!.y);
        await session.page.waitForFunction(
            () =>
                document.querySelector(
                    '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .page_container--rendered[data-page="5"] canvas',
                ) !== null,
            {timeout: 30_000},
        );
        await waitForPdfLoaded(session.page);
        const trace = await stopCommittedSurfaceSampler(session.page);
        const frames = trace.frames.filter((frame) => frame.interactionCheckpoint === 'restore');
        const details = JSON.stringify(
            frames.map((frame) => ({
                elapsedMs: frame.elapsedMs,
                kind: frame.kind,
                page: frame.pageNumber,
                phase: frame.openSurfacePhase,
                requestedPage: frame.openSurfaceDiagnostic?.viewportRequestedPage,
                shellRect: frame.shellRect,
            })),
        );

        expect(trace.errors ?? [], details).toEqual([]);
        expect(await getToolbarCurrentPage(session.page)).toBe(5);
        // The restore opens at the page the tab was left on: no frame of the
        // opening asks for another page.
        expect(
            frames.filter(
                (frame) =>
                    ['pending', 'geometry-committed', 'canvas-committed', 'viewport-committed'].includes(frame.openSurfacePhase ?? '') &&
                    frame.openSurfaceDiagnostic?.viewportRequestedPage !== '5',
            ),
            details,
        ).toEqual([]);
        // One skeleton, page 5's, then page 5 in its place, never back to the
        // bare viewer in between (behavior contract T5).
        const firstShellIndex = frames.findIndex((frame) => frame.kind === 'page-shell');
        expect(firstShellIndex, details).toBeGreaterThan(0);
        const opening = frames.slice(firstShellIndex);
        const firstCanvasIndex = opening.findIndex((frame) => frame.kind === 'committed-canvas');
        expect(firstCanvasIndex, details).toBeGreaterThan(0);
        expect(
            opening.slice(0, firstCanvasIndex).every((frame) => frame.kind === 'page-shell' && frame.pageNumber === 5),
            details,
        ).toBe(true);
        expect(
            opening.slice(firstCanvasIndex).every((frame) => frame.kind === 'committed-canvas' && frame.pageNumber === 5),
            details,
        ).toBe(true);
        const canvasRect = opening.at(-1)!.shellRect!;
        for (const shell of opening.slice(0, firstCanvasIndex)) {
            for (const key of ['height', 'left', 'top', 'width'] as const) {
                expect(Math.abs(shell.shellRect![key] - canvasRect[key]), details).toBeLessThanOrEqual(0.5);
            }
        }
    }, 120_000);
    it('keeps dry runs and metadata previews from selecting another tab', async () => {
        let session = sessionFixture.getSession();
        const settingsPath = resolve('.devkit/sessions', session.name, 'electron-user-data/settings.json');
        const settings = await session.page.evaluate(async () => {
            const api = (window as IE2EWindow).electronAPI;
            if (!api) {
                throw new Error('Electron settings bridge unavailable');
            }
            return api.settings.get();
        });
        await writeFile(
            settingsPath,
            JSON.stringify({
                ...settings,
                agentMcpEnabled: true,
            }),
        );
        const reservation = createServer();
        await new Promise<void>((resolve) => reservation.listen(0, '127.0.0.1', resolve));
        const address = reservation.address();
        if (!address || typeof address === 'string') {
            throw new Error('No task MCP port');
        }
        const port = address.port;
        await new Promise<void>((resolve, reject) => reservation.close((error) => (error ? reject(error) : resolve())));
        const token = randomBytes(32).toString('hex');
        session = await sessionFixture.restart({
            clean: false,
            extraEnv: {
                EVB_MCP_PORT: String(port),
                EVB_MCP_TOKEN: token,
            },
        });
        const {page} = session;
        const call = async (name: string, args: Record<string, unknown>) => {
            const response = await fetch(`http://127.0.0.1:${port}`, {
                method: 'POST',
                headers: {
                    'content-type': 'application/json',
                    authorization: `Bearer ${token}`,
                },
                body: JSON.stringify({
                    jsonrpc: '2.0',
                    id: name,
                    method: 'tools/call',
                    params: {
                        name,
                        arguments: args,
                    },
                }),
            });
            expect(response.ok).toBe(true);
            return (await response.json()).result;
        };
        await setTabMemoryPolicyForE2E(page, 'conservative');
        firstFixturePath = await createMultiPageTextFixturePdf(`passive-first-${Date.now()}.pdf`, 3);
        secondFixturePath = await createMultiPageTextFixturePdf(`passive-second-${Date.now()}.pdf`, 3);
        await openPdfInApp(page, firstFixturePath);
        await waitForPdfLoaded(page);
        await setupScrollToPage(page, 2);
        await createNewTab(session);
        await openPdfInApp(page, secondFixturePath);
        await waitForPdfLoaded(page);
        const targetTabId = await page.$eval('.tab.is-active[data-tab-id]', (tab) => tab.getAttribute('data-tab-id'));
        await activateTab(session, 0);
        await waitForPdfLoaded(page);
        const selectedTabId = await page.$eval('.tab.is-active[data-tab-id]', (tab) => tab.getAttribute('data-tab-id'));
        const readVisible = () =>
            page.evaluate(
                (pageNumber: number) => ({
                    selected: document.querySelector('.tab.is-active[data-tab-id]')?.getAttribute('data-tab-id'),
                    text: document.querySelector(
                        `.workspace-host[data-workspace-active="true"] .page_container[data-page="${pageNumber}"] .text-layer`,
                    )?.textContent,
                    zoom: [...document.querySelectorAll('.zoom-controls-display-value')].find(
                        (element) => element.getBoundingClientRect().width > 0,
                    )?.textContent,
                    dirty: [...document.querySelectorAll('.tab[data-tab-id]')].map((tab) => tab.className),
                }),
                point.page,
            );
        const point = await readSettledReadingPoint(session);
        await page.waitForFunction(
            (pageNumber: number) =>
                document
                    .querySelector(`.workspace-host[data-workspace-active="true"] .page_container[data-page="${pageNumber}"] .text-layer`)
                    ?.textContent?.includes('E2E Multi Page Fixture'),
            {},
            point.page,
        );
        const before = await readVisible();
        expect(before.selected).toBe(selectedTabId);
        expect(before.text).toContain('E2E Multi Page Fixture');
        expect(before.zoom).toMatch(/%/u);
        const originalBytes = await readFile(secondFixturePath);
        for (const id of ['view.activate_tab', 'view.go_to_page']) {
            expect(
                await call('evb_run_action', {
                    id,
                    tabId: targetTabId,
                    ...(id === 'view.go_to_page' ? {input: {page: 3}} : {}),
                    dryRun: true,
                }),
            ).toMatchObject({
                structuredContent: {
                    dryRun: true,
                    wouldRun: true,
                    targetTabId,
                },
            });
            expect(await readVisible()).toEqual(before);
            expect(await readSettledReadingPoint(session)).toEqual(point);
        }
        const snapshot = await call('evb_run_action', {id: 'workspace.snapshot'});
        const target = snapshot.structuredContent.tabs.find((tab: {tabId: string}) => tab.tabId === targetTabId);
        const preview = await call('evb_read_action', {
            id: 'bookmarks.preview_tree',
            tabId: targetTabId,
            input: {
                entries: [
                    {
                        level: 1,
                        title: 'Preview',
                        page: 2,
                    },
                ],
            },
        });
        console.info(`A40 metadata preview target mounted: ${target.workspaceAttached}`);
        if (target.workspaceAttached) {
            expect(preview.isError).not.toBe(true);
            expect(preview.structuredContent).toMatchObject({
                activeTabId: selectedTabId,
                targetTabId,
            });
        } else {
            expect(preview).toMatchObject({isError: true});
            expect(JSON.stringify(preview)).toContain('not available without activating it');
        }
        expect(await readVisible()).toEqual(before);
        expect(await readSettledReadingPoint(session)).toEqual(point);
        await setTabMemoryPolicyForE2E(page, 'aggressive');
        const cold = await call('evb_run_action', {id: 'workspace.snapshot'});
        expect(cold.structuredContent.tabs.find((tab: {tabId: string}) => tab.tabId === targetTabId).workspaceAttached).toBe(false);
        const refused = await call('evb_read_action', {
            id: 'page_labels.preview',
            tabId: targetTabId,
            input: {ranges: []},
        });
        expect(refused).toMatchObject({isError: true});
        expect(JSON.stringify(refused)).toContain('not available without activating it');
        expect(await readVisible()).toEqual(before);
        expect(await readSettledReadingPoint(session)).toEqual(point);
        expect(await readFile(secondFixturePath)).toEqual(originalBytes);
        await session.command('screenshot', ['a40-passive-tabs']);
    });

    it('keeps sidebar width, rendered page canvas, and thumbnails intact across warm PDF tab switches', async () => {
        const session = sessionFixture.getSession();
        await setTabMemoryPolicyForE2E(session.page, 'conservative');
        const firstPath = await createMultiPageTextFixturePdf(`warm-sidebar-first-${Date.now()}.pdf`, 3);
        const secondPath = await createMultiPageTextFixturePdf(`warm-sidebar-second-${Date.now()}.pdf`, 3);
        await openPdfInApp(session.page, firstPath);
        await waitForPdfLoaded(session.page);
        await openDocumentSidebarTab(session.page, 'Pages');
        await session.page.waitForFunction(
            () => {
                const host = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]');
                const thumbCanvas = host?.querySelector<HTMLCanvasElement>('.pdf-thumbnails [data-thumbnail-page="1"] canvas');
                const wrapper = host?.querySelector<HTMLElement>('.sidebar-wrapper:not(.is-closed)');
                return Boolean(thumbCanvas && thumbCanvas.width > 0 && wrapper && wrapper.getBoundingClientRect().width >= 270);
            },
            {timeout: 30_000},
        );
        await waitForViewportQuiet(session.page);

        const tab0State = await session.page.evaluate(() => {
            const tabId = document.querySelector<HTMLElement>('.tab-list .tab.is-active[data-tab-id]')?.dataset.tabId ?? null;
            const host = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]');
            const sidebarWidth = host?.querySelector<HTMLElement>('.sidebar-wrapper')?.getBoundingClientRect().width ?? 0;
            return {
                sidebarWidth,
                tabId,
            };
        });
        expect(tab0State.tabId).toBeTruthy();
        expect(tab0State.sidebarWidth).toBeGreaterThanOrEqual(270);

        await createNewTab(session);
        await openPdfInApp(session.page, secondPath);
        await waitForPdfLoaded(session.page);
        await waitForViewportQuiet(session.page);
        const tab1Id = await session.page.$eval(
            '.tab-list .tab.is-active[data-tab-id]',
            (element) => (element as HTMLElement).dataset.tabId ?? '',
        );
        expect(tab1Id).toBeTruthy();

        const startSwitchProbe = async (targetTabId: string, expectSidebar: boolean) => {
            await session.page.evaluate(
                (tabId: string, checkSidebar: boolean) => {
                    const state = {
                        minSidebarWidth: Number.POSITIVE_INFINITY,
                        maxSidebarWidth: 0,
                        missingPageCanvasFrames: 0,
                        missingThumbnailCanvasFrames: 0,
                        sampledActiveFrames: 0,
                        skeletonFlashFrames: 0,
                        thumbnailPlaceholderFrames: 0,
                        stopped: false,
                    };
                    const isPainted = (element: HTMLElement | null) => {
                        if (!element?.isConnected) {
                            return false;
                        }
                        const rect = element.getBoundingClientRect();
                        return (
                            rect.width > 0 &&
                            rect.height > 0 &&
                            element.checkVisibility({
                                opacityProperty: true,
                                visibilityProperty: true,
                            })
                        );
                    };
                    const sample = () => {
                        const host = document.querySelector<HTMLElement>(`.workspace-host[data-workspace-tab-id="${tabId}"]`);
                        if (!host || window.getComputedStyle(host).display === 'none') {
                            return;
                        }
                        state.sampledActiveFrames += 1;
                        const pageCanvas = host.querySelector<HTMLCanvasElement>('.page_container--rendered[data-page="1"] canvas');
                        if (!pageCanvas || pageCanvas.width <= 0 || !isPainted(pageCanvas)) {
                            state.missingPageCanvasFrames += 1;
                        }
                        if (checkSidebar) {
                            const wrapper = host.querySelector<HTMLElement>('.sidebar-wrapper');
                            const width = wrapper?.getBoundingClientRect().width ?? 0;
                            state.minSidebarWidth = Math.min(state.minSidebarWidth, width);
                            state.maxSidebarWidth = Math.max(state.maxSidebarWidth, width);
                            const firstThumb = host.querySelector<HTMLElement>('.pdf-thumbnails [data-thumbnail-page="1"]');
                            if (firstThumb?.querySelector('.document-thumbnail-list__placeholder')) {
                                state.thumbnailPlaceholderFrames += 1;
                            }
                            const thumbCanvas = firstThumb?.querySelector<HTMLCanvasElement>('canvas') ?? null;
                            if (!thumbCanvas || thumbCanvas.width <= 0 || !isPainted(thumbCanvas)) {
                                state.missingThumbnailCanvasFrames += 1;
                            }
                        }
                        const hasPaintedSkeleton = Array.from(host.querySelectorAll<HTMLElement>('.document-page-skeleton')).some((el) =>
                            isPainted(el),
                        );
                        if (hasPaintedSkeleton) {
                            state.skeletonFlashFrames += 1;
                        }
                    };
                    const observer = new MutationObserver(sample);
                    observer.observe(document.body, {
                        attributes: true,
                        childList: true,
                        subtree: true,
                    });
                    const tick = () => {
                        sample();
                        if (!state.stopped) {
                            requestAnimationFrame(tick);
                        }
                    };
                    requestAnimationFrame(tick);
                    Object.assign(window, {
                        __warmTabSwitchProbe: {
                            finish: () => {
                                state.stopped = true;
                                observer.disconnect();
                                sample();
                                return state;
                            },
                        },
                    });
                },
                targetTabId,
                expectSidebar,
            );
        };
        const finishSwitchProbe = () =>
            session.page.evaluate(() => {
                const probeWindow = window as Window & {
                    __warmTabSwitchProbe?: {
                        finish: () => {
                            minSidebarWidth: number;
                            maxSidebarWidth: number;
                            missingPageCanvasFrames: number;
                            missingThumbnailCanvasFrames: number;
                            sampledActiveFrames: number;
                            skeletonFlashFrames: number;
                            thumbnailPlaceholderFrames: number;
                        };
                    };
                };
                return probeWindow.__warmTabSwitchProbe!.finish();
            });

        await startSwitchProbe(tab0State.tabId!, true);
        await clickAsUser(session.page, `.tab-list .tab[data-tab-id="${tab0State.tabId!}"]`);
        await session.page.waitForFunction(
            (tabId: string) =>
                document.querySelector<HTMLElement>(`.workspace-host[data-workspace-tab-id="${tabId}"][data-workspace-active="true"]`) !==
                null,
            {timeout: 15_000},
            tab0State.tabId!,
        );
        await waitForViewportQuiet(session.page);
        const tab0Probe = await finishSwitchProbe();

        expect(tab0Probe.sampledActiveFrames, JSON.stringify(tab0Probe)).toBeGreaterThan(0);
        expect(
            Math.abs(tab0Probe.minSidebarWidth - tab0State.sidebarWidth),
            `Sidebar collapsed/grew on warm tab switch: expected ~${tab0State.sidebarWidth}, got ${JSON.stringify(tab0Probe)}`,
        ).toBeLessThanOrEqual(1);
        expect(
            Math.abs(tab0Probe.maxSidebarWidth - tab0State.sidebarWidth),
            `Sidebar grew on warm tab switch: expected ~${tab0State.sidebarWidth}, got ${JSON.stringify(tab0Probe)}`,
        ).toBeLessThanOrEqual(1);
        expect(tab0Probe.missingPageCanvasFrames, `Warm tab 0 lost its painted page canvas: ${JSON.stringify(tab0Probe)}`).toBe(0);
        expect(tab0Probe.missingThumbnailCanvasFrames, `Warm tab 0 lost its painted thumbnail canvas: ${JSON.stringify(tab0Probe)}`).toBe(
            0,
        );
        expect(tab0Probe.skeletonFlashFrames, `Warm tab 0 flashed a skeleton: ${JSON.stringify(tab0Probe)}`).toBe(0);
        expect(tab0Probe.thumbnailPlaceholderFrames, `Warm tab 0 thumbnails reset to placeholders: ${JSON.stringify(tab0Probe)}`).toBe(0);

        await startSwitchProbe(tab1Id, false);
        await clickAsUser(session.page, `.tab-list .tab[data-tab-id="${tab1Id}"]`);
        await session.page.waitForFunction(
            (tabId: string) =>
                document.querySelector<HTMLElement>(`.workspace-host[data-workspace-tab-id="${tabId}"][data-workspace-active="true"]`) !==
                null,
            {timeout: 15_000},
            tab1Id,
        );
        await waitForViewportQuiet(session.page);
        const tab1Probe = await finishSwitchProbe();

        expect(tab1Probe.sampledActiveFrames, JSON.stringify(tab1Probe)).toBeGreaterThan(0);
        expect(tab1Probe.missingPageCanvasFrames, `Warm tab 1 lost its painted page canvas: ${JSON.stringify(tab1Probe)}`).toBe(0);
        expect(tab1Probe.skeletonFlashFrames, `Warm tab 1 flashed a skeleton: ${JSON.stringify(tab1Probe)}`).toBe(0);
    });

    it('holds the opening skeleton during a fast PDF open and fades it in when an open is delayed', async () => {
        const session = sessionFixture.getSession();
        const fastPath = await createMultiPageTextFixturePdf(`fast-open-skeleton-${Date.now()}.pdf`, 1);
        const slowPath = await createMultiPageTextFixturePdf(`slow-open-skeleton-${Date.now()}.pdf`, 1);

        // Prime page-shape cache once so the fast reopen has immediate opening geometry.
        await openPdfInApp(session.page, fastPath);
        await waitForPdfLoaded(session.page);
        await createNewTab(session);

        await session.page.evaluate(() => {
            const style = getComputedStyle(document.documentElement);
            const rawDelay = style.getPropertyValue('--app-document-page-skeleton-reveal-delay').trim();
            const delayMs = Number.parseFloat(rawDelay) * (rawDelay.endsWith('ms') ? 1 : 1000);
            const state = {
                delayMs,
                firstSkeletonAtMs: null as number | null,
                firstPaintedSkeletonElapsedMs: null as number | null,
                paintedSkeletonBeforeDelay: 0,
                stopped: false,
            };
            const sample = () => {
                const host = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]');
                if (!host) {
                    return;
                }
                for (const skeleton of host.querySelectorAll<HTMLElement>('.document-page-skeleton')) {
                    if (skeleton.closest('.document-viewer-fling-backdrop')) {
                        continue;
                    }
                    const rect = skeleton.getBoundingClientRect();
                    if (rect.width <= 0 || rect.height <= 0) {
                        continue;
                    }
                    const now = performance.now();
                    if (state.firstSkeletonAtMs === null) {
                        state.firstSkeletonAtMs = now;
                    }
                    const elapsed = now - state.firstSkeletonAtMs;
                    const painted = skeleton.checkVisibility({
                        opacityProperty: true,
                        visibilityProperty: true,
                    });
                    if (painted) {
                        if (state.firstPaintedSkeletonElapsedMs === null) {
                            state.firstPaintedSkeletonElapsedMs = elapsed;
                        }
                        if (elapsed < state.delayMs) {
                            state.paintedSkeletonBeforeDelay += 1;
                        }
                    }
                }
            };
            const observer = new MutationObserver(sample);
            observer.observe(document.body, {
                attributes: true,
                childList: true,
                subtree: true,
            });
            const tick = () => {
                sample();
                if (!state.stopped) {
                    requestAnimationFrame(tick);
                }
            };
            requestAnimationFrame(tick);
            Object.assign(window, {
                __fastOpenSkeletonProbe: {
                    finish: () => {
                        state.stopped = true;
                        observer.disconnect();
                        sample();
                        return state;
                    },
                },
            });
        });

        await openPdfInApp(session.page, fastPath);
        await waitForPdfLoaded(session.page);
        const fastProbe = await session.page.evaluate(() => {
            const probeWindow = window as Window & {
                __fastOpenSkeletonProbe?: {
                    finish: () => {
                        delayMs: number;
                        firstSkeletonAtMs: number | null;
                        firstPaintedSkeletonElapsedMs: number | null;
                        paintedSkeletonBeforeDelay: number;
                    };
                };
            };
            return probeWindow.__fastOpenSkeletonProbe!.finish();
        });
        expect(fastProbe.delayMs).toBeGreaterThan(0);
        expect(
            fastProbe.paintedSkeletonBeforeDelay,
            `Fast PDF open flashed a painted skeleton before the reveal delay: ${JSON.stringify(fastProbe)}`,
        ).toBe(0);

        // A delayed open with remembered opening geometry still reveals the
        // skeleton once it outlasts the reveal delay.
        await setRememberPlaceAsUser(session, true);
        let releaseSlowOpen = false;
        const slowRef = requireDocumentRef(slowPath);
        try {
            await openPdfInApp(session.page, slowPath);
            await waitForPdfLoaded(session.page);
            const tabCountBeforeClose = await session.page.evaluate(() => document.querySelectorAll('.tab-list .tab[data-tab-id]').length);
            await clickAsUser(session.page, '.tab-list .tab.is-active .tab-close');
            await session.page.waitForFunction(
                (previousCount: number) => document.querySelectorAll('.tab-list .tab[data-tab-id]').length < previousCount,
                {timeout: 15_000},
                tabCountBeforeClose,
            );
            await createNewTab(session);
            await session.page.waitForSelector('.workspace-host[data-workspace-active="true"] .workspace-host__start .recent-row--data', {
                timeout: 15_000,
                visible: true,
            });
            expect(await session.page.evaluate((ref) => window.__deferDocumentOpenForAutomation?.(ref) ?? false, slowRef)).toBe(true);
            releaseSlowOpen = true;
            await clickFoundAsUser(
                session.page,
                (targetSourcePath: string) =>
                    Array.from(
                        document.querySelectorAll<HTMLElement>(
                            '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .recent-row--data:not(.recent-row--skeleton)',
                        ),
                    )
                        .find((candidate) => candidate.dataset.recentSource === targetSourcePath)
                        ?.querySelector<HTMLButtonElement>('button.recent-open'),
                slowPath,
                {description: `recent open button for ${slowPath}`},
            );
            await session.page.waitForFunction(
                () => {
                    const host = document.querySelector<HTMLElement>(
                        '.editor-pane.is-active .workspace-host[data-workspace-active="true"]',
                    );
                    return Array.from(host?.querySelectorAll<HTMLElement>('.document-page-skeleton') ?? []).some((el) => {
                        if (el.closest('.document-viewer-fling-backdrop')) {
                            return false;
                        }
                        const rect = el.getBoundingClientRect();
                        return (
                            rect.width > 0 &&
                            rect.height > 0 &&
                            el.checkVisibility({
                                opacityProperty: true,
                                visibilityProperty: true,
                            })
                        );
                    });
                },
                {timeout: 5_000},
            );
            await session.page.evaluate((ref) => window.__releaseDocumentOpenForAutomation?.(ref) ?? false, slowRef);
            releaseSlowOpen = false;
            await waitForPdfLoaded(session.page);
        } finally {
            if (releaseSlowOpen) {
                await session.page.evaluate((ref) => window.__releaseDocumentOpenForAutomation?.(ref) ?? false, slowRef);
            }
            await setRememberPlaceAsUser(session, false);
        }
    });
});
