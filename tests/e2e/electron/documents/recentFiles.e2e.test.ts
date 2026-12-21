import { describe, expect, it } from 'vitest';
import { delay } from 'es-toolkit/promise';
import { activateMenuItemAsUser, clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import { copyFileSync, mkdirSync, readFileSync, unlinkSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import {
    createFixturePath,
    createMultiPageTextFixturePdf,
    createOutlinePageLabelFixturePdf,
    createScannedTextFixturePdf,
    fixtureBookmark,
    resolveDjvuFixturePath,
    selectFixtureDescribe,
} from '@tests/e2e/electron/helpers/fixtures';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { clickAnnotationTool, waitForNoOpenNoteWindows } from '@tests/e2e/electron/helpers/viewerAnnotations';
import { readWorkspaceRecoveryRecords } from '@scripts/electron-run/electronRunWorkspaceCheckpoint';
import type { IWorkspaceCheckpoint } from '@contracts/workspaceCheckpoint';
import type { IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import {
    clickVisibleToolbarButton,
    goToPageViaToolbar,
    openDjvuInApp,
    openPdfInApp,
    openDocumentSidebarTab,
    waitForToolbarCurrentPage,
    waitForDjvuLoaded,
    waitForActiveDocumentSource,
    waitForPdfLoaded,
    waitForViewerInteractive,
    setRememberPlaceAsUser,
} from '@tests/e2e/electron/helpers/viewerCore';
import { waitForViewportQuiet } from '@tests/e2e/electron/helpers/viewportPageObservation';
import { evaluateInPage, waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { callWorkspaceCommand } from '@tests/e2e/electron/helpers/workspaceExpose';

const RECENT_ROW_TIMEOUT_MS = 15_000;
const RECENT_OPEN_TIMEOUT_MS = 12_000;
const RECENT_STARTUP_STABILITY_MS = 1_500;
const RECENT_POLL_INTERVAL_MS = 50;

interface IRecentOpenDomState {
    hasHost: boolean;
    hasLoader: boolean;
    hasViewer: boolean;
    hasRenderedContent: boolean;
    recentRowVisible: boolean;
    visibleRecentRows: number;
    visibleText: string;
}

async function waitForOpenCheckpoint(session: IElectronE2ESession, sourcePath: string, page: number, zoom: string) {
    await expect
        .poll(
            () => {
                const tab = readWorkspaceRecoveryRecords<{ checkpoint: IWorkspaceCheckpoint }>(session.name)
                    .flatMap((record) => record.checkpoint.tabs)
                    .find((candidate) => candidate.sourceRef === sourcePath);
                return (
                    tab && {
                        page: tab.currentPage,
                        zoomMode: tab.zoomMode,
                        zoom: `${Math.round((tab.zoom ?? 0) * 100)}%`,
                    }
                );
            },
            { timeout: RECENT_ROW_TIMEOUT_MS },
        )
        .toEqual({
            page,
            // A fit checkpoint retains the last manual scale even while it displays a different zoom.
            zoomMode: 'custom',
            zoom,
        });
}

async function readRecentOpenDomState(session: IElectronE2ESession, sourcePath: string): Promise<IRecentOpenDomState> {
    return evaluateInPage(
        session.page,
        (targetSourcePath: string) => {
            const isVisible = (element: HTMLElement) => {
                let current: HTMLElement | null = element;
                while (current) {
                    const style = window.getComputedStyle(current);
                    if (style.display === 'none' || style.visibility === 'hidden' || Number(style.opacity || '1') === 0) {
                        return false;
                    }
                    current = current.parentElement;
                }
                const rect = element.getBoundingClientRect();
                return rect.width > 0 && rect.height > 0;
            };
            const activeHost =
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]') ??
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host') ??
                document.querySelector<HTMLElement>('.workspace-host');
            if (!activeHost) {
                return {
                    hasHost: false,
                    hasLoader: false,
                    hasViewer: false,
                    hasRenderedContent: false,
                    recentRowVisible: false,
                    visibleRecentRows: 0,
                    visibleText: '',
                };
            }

            const recentRows = Array.from(activeHost.querySelectorAll<HTMLElement>('.recent-row--data:not(.recent-row--skeleton)')).filter(
                isVisible,
            );
            const viewer = activeHost.querySelector<HTMLElement>('#pdf-viewer');
            const hasOpeningSurface = Array.from(
                activeHost.querySelectorAll<HTMLElement>(
                    '.document-viewer-chassis__opening-page, .document-page-source-feature-pack__page',
                ),
            ).some(isVisible);
            const hasRenderedContent = Array.from(
                viewer?.querySelectorAll<HTMLElement>('.page_canvas canvas, .text-layer span') ?? [],
            ).some(isVisible);

            return {
                hasHost: true,
                hasLoader: Array.from(activeHost.querySelectorAll<HTMLElement>('.workspace-host__loading')).some(isVisible),
                hasViewer: hasOpeningSurface || hasRenderedContent,
                hasRenderedContent,
                recentRowVisible: recentRows.some((row) => row.dataset.recentSource === targetSourcePath),
                visibleRecentRows: recentRows.length,
                visibleText: (activeHost.textContent ?? '').replace(/\s+/g, ' ').trim().slice(0, 300),
            };
        },
        sourcePath,
    );
}

function describeRecentOpenDomState(state: IRecentOpenDomState) {
    return JSON.stringify(state);
}

const READING_VIEW_PAGE_COUNT = 16;

// The place a reader sees: the toolbar's page and zoom, and that page's own
// text drawn in the viewport.
async function expectReadingPlace(session: IElectronE2ESession, pageNumber: number, zoomLabel: string) {
    await waitForToolbarCurrentPage(session.page, pageNumber);
    await waitForFunctionInPage(
        session.page,
        (expected: { pageCount: number; pageNumber: number; zoomLabel: string }) => {
            const viewport = document
                .querySelector<HTMLElement>('.editor-pane.is-active [data-document-viewer-chassis-viewport]')
                ?.getBoundingClientRect();
            const container = document.querySelector<HTMLElement>(
                `.editor-pane.is-active #pdf-viewer .page_container[data-page="${expected.pageNumber}"]`,
            );
            const rect = container?.getBoundingClientRect();
            const zoom = document.querySelector('#editor-global-toolbar-host .zoom-controls-display-value')?.textContent?.trim();
            return Boolean(
                viewport &&
                rect &&
                rect.bottom > viewport.top &&
                rect.top < viewport.bottom &&
                container
                    ?.querySelector('.text-layer')
                    ?.textContent?.includes(`E2E Multi Page Fixture ${expected.pageNumber}/${expected.pageCount}`) &&
                zoom === expected.zoomLabel,
            );
        },
        { timeout: RECENT_OPEN_TIMEOUT_MS },
        {
            pageCount: READING_VIEW_PAGE_COUNT,
            pageNumber,
            zoomLabel,
        },
    );
}

function readZoomLabel(session: IElectronE2ESession) {
    return evaluateInPage(
        session.page,
        () => document.querySelector('#editor-global-toolbar-host .zoom-controls-display-value')?.textContent?.trim() ?? '',
    );
}

// Each Zoom In shows a new zoom before the next is pressed.
async function zoomInTwiceAsReader(session: IElectronE2ESession, before: string) {
    let shown = before;
    for (let step = 0; step < 2; step += 1) {
        await clickVisibleToolbarButton(session.page, 'Zoom In');
        await waitForFunctionInPage(
            session.page,
            (previous: string) => {
                const zoom = document.querySelector('#editor-global-toolbar-host .zoom-controls-display-value')?.textContent?.trim();
                return Boolean(zoom) && zoom !== previous;
            },
            { timeout: RECENT_OPEN_TIMEOUT_MS },
            shown,
        );
        shown = await readZoomLabel(session);
    }
    return shown;
}

// From now on, the pages drawn with content (a PDF page's raster, a DjVu
// page's committed image), in the order they are drawn.
// Record the first pages painted inside the viewport: a rendered PDF page or a
// decoded committed page image. Pages committed offscreen are not seen.
async function recordDrawnPages(session: IElectronE2ESession) {
    await evaluateInPage(session.page, () => {
        const drawn: number[] = [];
        (window as Window & { __drawnPagesForTest?: number[] }).__drawnPagesForTest = drawn;
        const record = () => {
            const viewport = document
                .querySelector<HTMLElement>('.editor-pane.is-active [data-document-viewer-chassis-viewport]')
                ?.getBoundingClientRect();
            for (const page of document.querySelectorAll<HTMLElement>('.editor-pane.is-active [data-document-page-number]')) {
                const pageNumber = Number(page.dataset.documentPageNumber);
                if (!viewport || drawn.includes(pageNumber)) {
                    continue;
                }
                const image = page.querySelector<HTMLImageElement>('img[data-document-page-visual="committed"]');
                const painted = page.classList.contains('page_container--rendered')
                    ? page
                    : image?.complete && image.naturalWidth > 0
                      ? image
                      : null;
                const rect = painted?.getBoundingClientRect();
                if (
                    rect &&
                    rect.bottom > viewport.top &&
                    rect.top < viewport.bottom &&
                    rect.right > viewport.left &&
                    rect.left < viewport.right
                ) {
                    drawn.push(pageNumber);
                }
            }
            if (drawn.length === 0) {
                requestAnimationFrame(record);
            }
        };
        requestAnimationFrame(record);
    });
}

// The first page drawn is the remembered one or its neighbour, never page 1
// painted and then replaced.
async function expectFirstDrawnPageNear(session: IElectronE2ESession, pageNumber: number) {
    const drawn = await evaluateInPage(
        session.page,
        () => (window as Window & { __drawnPagesForTest?: number[] }).__drawnPagesForTest ?? [],
    );
    expect(drawn.length, JSON.stringify(drawn)).toBeGreaterThan(0);
    expect(Math.abs(drawn[0]! - pageNumber), JSON.stringify(drawn)).toBeLessThanOrEqual(1);
}

// Quit through the installed menu's accelerator, as the reader would, and wait
// for this window to go: the quit must pass the window's close decision.
async function quitAsUser(session: IElectronE2ESession) {
    const windowClosed = new Promise<void>((resolve) => session.page.once('close', () => resolve()));
    await activateMenuItemAsUser(session.page, { accelerator: 'CmdOrCtrl+Q' });
    await windowClosed;
}

async function waitForRecentFileRow(session: IElectronE2ESession, sourcePath: string) {
    await waitForFunctionInPage(
        session.page,
        (targetSourcePath: string) => {
            return Array.from(
                document.querySelectorAll<HTMLElement>(
                    '.workspace-host[data-workspace-active="true"] .recent-row--data:not(.recent-row--skeleton)',
                ),
            ).some((row) => row.dataset.recentSource === targetSourcePath);
        },
        { timeout: RECENT_ROW_TIMEOUT_MS },
        sourcePath,
    );
}

async function clickRecentFile(session: IElectronE2ESession, sourcePath: string) {
    await waitForRecentFileRow(session, sourcePath);

    await clickFoundAsUser(
        session.page,
        (targetSourcePath: string) =>
            Array.from(
                document.querySelectorAll<HTMLElement>(
                    '.workspace-host[data-workspace-active="true"] .recent-row--data:not(.recent-row--skeleton)',
                ),
            )
                .find((candidate) => candidate.dataset.recentSource === targetSourcePath)
                ?.querySelector<HTMLButtonElement>('button.recent-open'),
        sourcePath,
        { description: `recent open button for ${sourcePath}` },
    );
}

async function waitForStartupOverlayRemoved(session: IElectronE2ESession) {
    await waitForFunctionInPage(session.page, () => document.querySelector('#evb-startup-overlay') === null, {
        timeout: RECENT_ROW_TIMEOUT_MS,
    });
}

async function assertRecentListStaysStableBeforeOpen(session: IElectronE2ESession, sourcePath: string) {
    await waitForRecentFileRow(session, sourcePath);

    const deadline = Date.now() + RECENT_STARTUP_STABILITY_MS;
    while (Date.now() < deadline) {
        const state = await readRecentOpenDomState(session, sourcePath);
        if (state.hasLoader) {
            throw new Error(`Recent files list returned to loader after first render: ${describeRecentOpenDomState(state)}`);
        }
        if (!state.recentRowVisible || state.hasViewer) {
            throw new Error(`Recent files list did not remain stable before click: ${describeRecentOpenDomState(state)}`);
        }
        await delay(RECENT_POLL_INTERVAL_MS);
    }
}

async function waitForRecentPdfOpen(session: IElectronE2ESession, sourcePath: string) {
    const deadline = Date.now() + RECENT_OPEN_TIMEOUT_MS;
    let sawOpenAttempt = false;
    let lastState: IRecentOpenDomState | null = null;

    while (Date.now() < deadline) {
        const state = await readRecentOpenDomState(session, sourcePath);
        lastState = state;

        if (state.hasLoader || state.hasViewer) {
            sawOpenAttempt = true;
        }

        if (sawOpenAttempt && state.recentRowVisible && !state.hasViewer && !state.hasLoader) {
            throw new Error(
                `Recent file "${sourcePath}" returned to the placeholder instead of opening: ${describeRecentOpenDomState(state)}`,
            );
        }

        if (state.hasViewer && state.hasRenderedContent) {
            await waitForPdfLoaded(session.page, RECENT_OPEN_TIMEOUT_MS);
            return;
        }

        await delay(RECENT_POLL_INTERVAL_MS);
    }

    throw new Error(
        `Recent file "${sourcePath}" did not settle into a loaded viewer: ${describeRecentOpenDomState(
            lastState ?? {
                hasHost: false,
                hasLoader: false,
                hasViewer: false,
                hasRenderedContent: false,
                recentRowVisible: false,
                visibleRecentRows: 0,
                visibleText: '',
            },
        )}`,
    );
}

async function waitForRecentDjvuOpen(session: IElectronE2ESession, sourcePath: string) {
    const deadline = Date.now() + RECENT_OPEN_TIMEOUT_MS;
    let sawOpenAttempt = false;
    let lastState: IRecentOpenDomState | null = null;

    while (Date.now() < deadline) {
        const state = await readRecentOpenDomState(session, sourcePath);
        lastState = state;

        // The persisted source path is already present in the Recent row, so
        // source text cannot prove that the open transaction owns the
        // workspace. Start failure detection only after a loader or viewer
        // surface has positively claimed it.
        if (state.hasLoader || state.hasViewer) {
            sawOpenAttempt = true;
        }

        if (sawOpenAttempt && state.recentRowVisible && !state.hasViewer && !state.hasLoader) {
            throw new Error(
                `Recent DjVu "${sourcePath}" returned to the placeholder instead of opening: ${describeRecentOpenDomState(state)}`,
            );
        }

        const loaded = await evaluateInPage(session.page, () => {
            const activeHost =
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host') ??
                document.querySelector<HTMLElement>('.workspace-host');
            return (activeHost?.querySelectorAll('[data-testid="document-page-source-image"]').length ?? 0) > 0;
        });
        if (loaded) {
            await waitForDjvuLoaded(session.page, RECENT_OPEN_TIMEOUT_MS);
            return;
        }

        await delay(RECENT_POLL_INTERVAL_MS);
    }

    throw new Error(
        `Recent DjVu "${sourcePath}" did not settle into a loaded viewer: ${describeRecentOpenDomState(
            lastState ?? {
                hasHost: false,
                hasLoader: false,
                hasViewer: false,
                hasRenderedContent: false,
                recentRowVisible: false,
                visibleRecentRows: 0,
                visibleText: '',
            },
        )}`,
    );
}

describe('Electron E2E - Recent Files', () => {
    const sessionName = `e2e-recent-files-${Date.now()}`;

    const sessionFixture = createElectronE2ESessionFixture({ sessionName });

    it('opens the exact recent source when two files share a basename', async () => {
        let session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-recent-duplicate-basename-${Date.now()}`,
        });

        const sharedName = 'duplicate-recent-source.pdf';
        const firstPath = createFixturePath(`duplicate-source-a/${sharedName}`);
        const secondPath = createFixturePath(`duplicate-source-b/${sharedName}`);
        mkdirSync(dirname(firstPath), { recursive: true });
        mkdirSync(dirname(secondPath), { recursive: true });
        await createScannedTextFixturePdf(`duplicate-source-a/${sharedName}`, 'EVB SOURCE A');
        await createScannedTextFixturePdf(`duplicate-source-b/${sharedName}`, 'EVB SOURCE B');
        const secondBeforeSave = readFileSync(secondPath);

        await openPdfInApp(session.page, firstPath);
        await waitForPdfLoaded(session.page);
        await expect(callWorkspaceCommand<boolean>(session.page, 'handleRotateCw', [[1]])).resolves.toMatchObject({
            called: true,
            value: true,
        });
        await expect(callWorkspaceCommand<boolean>(session.page, 'handleSave')).resolves.toMatchObject({
            called: true,
            value: true,
        });
        expect(readFileSync(secondPath)).toEqual(secondBeforeSave);
        await openPdfInApp(session.page, secondPath);
        await waitForPdfLoaded(session.page);
        session = await sessionFixture.restart({ clean: false });

        await waitForStartupOverlayRemoved(session);
        await waitForRecentFileRow(session, firstPath);
        await waitForRecentFileRow(session, secondPath);
        expect(
            await evaluateInPage(
                session.page,
                (paths: string[]) =>
                    paths.map(
                        (path) =>
                            Array.from(document.querySelectorAll<HTMLElement>('.recent-row--data:not(.recent-row--skeleton)')).filter(
                                (row) => row.dataset.recentSource === path,
                            ).length,
                    ),
                [firstPath, secondPath],
            ),
        ).toEqual([1, 1]);

        await clickRecentFile(session, firstPath);
        await waitForRecentPdfOpen(session, firstPath);
        await waitForActiveDocumentSource(session.page, firstPath);
        session = await sessionFixture.restart({ clean: false });
        await waitForStartupOverlayRemoved(session);
        await waitForRecentFileRow(session, secondPath);
        await clickRecentFile(session, secondPath);
        await waitForRecentPdfOpen(session, secondPath);
        await waitForActiveDocumentSource(session.page, secondPath);
    });

    it('reopens a closed PDF at defaults unless remembering is enabled, and keeps an open checkpoint', async () => {
        const fixturePath = await createMultiPageTextFixturePdf(`recent-reading-view-${Date.now()}.pdf`, READING_VIEW_PAGE_COUNT);
        // Open File answers with the fixture, as the native dialog would.
        const extraEnv = { EVB_E2E_OPEN_DIALOG_PATH: fixturePath };
        let session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-recent-reading-view-${Date.now()}`,
            extraEnv,
        });

        await openPdfInApp(session.page, fixturePath);
        await waitForPdfLoaded(session.page);
        const defaultZoomLabel = await readZoomLabel(session);
        await goToPageViaToolbar(session.page, 11);
        await zoomInTwiceAsReader(session, defaultZoomLabel);
        await clickAsUser(session.page, '.editor-pane.is-active .tab.is-active .tab-close');
        await waitForRecentFileRow(session, fixturePath);
        await clickRecentFile(session, fixturePath);
        await waitForRecentPdfOpen(session, fixturePath);
        await expectReadingPlace(session, 1, defaultZoomLabel);

        // Open documents belong to the checkpoint even with ordinary reopen restoration off.
        await goToPageViaToolbar(session.page, 11);
        const checkpointZoom = await zoomInTwiceAsReader(session, defaultZoomLabel);
        await waitForOpenCheckpoint(session, fixturePath, 11, checkpointZoom);
        session = await sessionFixture.restart({
            clean: false,
            hard: true,
            extraEnv,
        });
        await waitForPdfLoaded(session.page);
        await expectReadingPlace(session, 11, checkpointZoom);

        await setRememberPlaceAsUser(session, true);
        await goToPageViaToolbar(session.page, 11);
        await openDocumentSidebarTab(session.page, 'Pages');
        await clickAsUser(session.page, '#editor-global-toolbar-host .zoom-controls-display');
        await clickAsUser(session.page, '.zoom-chip-custom-input', { count: 3 });
        await session.page.keyboard.type('140');
        await session.page.keyboard.press('Enter');
        const readingZoomLabel = '140%';
        await expectReadingPlace(session, 11, readingZoomLabel);
        await waitForViewerInteractive(session.page);
        await waitForViewportQuiet(session.page);
        const viewport = await session.page.$eval('.editor-pane.is-active [data-document-viewer-chassis-viewport]', (element) =>
            element.getBoundingClientRect().toJSON(),
        );
        await session.page.mouse.move(viewport.x + viewport.width / 2, viewport.y + viewport.height / 2);
        await session.page.mouse.wheel({ deltaY: 230 });
        await waitForViewportQuiet(session.page);
        const readPoint = () =>
            evaluateInPage(session.page, () => {
                const viewport = document.querySelector<HTMLElement>('.editor-pane.is-active [data-document-viewer-chassis-viewport]')!;
                const box = viewport.getBoundingClientRect();
                const x = box.left + viewport.clientLeft + viewport.clientWidth / 2;
                const y = box.top + viewport.clientTop + viewport.clientHeight / 2;
                const page = Array.from(viewport.querySelectorAll<HTMLElement>('.page_container--rendered[data-page]')).find((element) => {
                    const rect = element.getBoundingClientRect();
                    return x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom;
                })!;
                const rect = page.getBoundingClientRect();
                return {
                    page: Number(page.dataset.page),
                    x: (x - rect.left) / rect.width,
                    y: (y - rect.top) / rect.height,
                    width: rect.width,
                    height: rect.height,
                    painted: (page.querySelector<HTMLCanvasElement>('canvas')?.width ?? 0) > 0,
                };
            });
        const beforeClose = await readPoint();
        expect(beforeClose.page).toBe(11);
        expect(beforeClose.painted).toBe(true);

        await clickAsUser(session.page, '.editor-pane.is-active .tab.is-active .tab-close');
        await waitForRecentFileRow(session, fixturePath);
        await recordDrawnPages(session);
        await clickAsUser(session.page, '.editor-pane.is-active .start-open-panel .open-panel-cta');
        await waitForPdfLoaded(session.page);
        await expectReadingPlace(session, 11, readingZoomLabel);
        await expectFirstDrawnPageNear(session, 11);
        await waitForViewerInteractive(session.page);
        await waitForViewportQuiet(session.page);
        const afterReopen = await readPoint();
        expect(afterReopen.page).toBe(11);
        expect(afterReopen.painted).toBe(true);
        expect(
            Math.abs(afterReopen.x - beforeClose.x) * afterReopen.width,
            JSON.stringify({
                beforeClose,
                afterReopen,
            }),
        ).toBeLessThanOrEqual(1);
        expect(
            Math.abs(afterReopen.y - beforeClose.y) * afterReopen.height,
            JSON.stringify({
                beforeClose,
                afterReopen,
            }),
        ).toBeLessThanOrEqual(1);

        await waitForOpenCheckpoint(session, fixturePath, 11, readingZoomLabel);
        session = await sessionFixture.restart({
            clean: false,
            hard: true,
            extraEnv,
        });
        await waitForPdfLoaded(session.page);
        await expectReadingPlace(session, 11, readingZoomLabel);

        // Quitting remembers the place the reader moved to since the reopen.
        await goToPageViaToolbar(session.page, 13);
        await quitAsUser(session);
        session = await sessionFixture.restart({
            clean: false,
            extraEnv,
        });

        await waitForStartupOverlayRemoved(session);
        await recordDrawnPages(session);
        await clickRecentFile(session, fixturePath);
        await waitForRecentPdfOpen(session, fixturePath);
        await expectReadingPlace(session, 13, readingZoomLabel);
        await expectFirstDrawnPageNear(session, 13);

        // Clear History forgets the place with the file: the next open starts at the defaults.
        await clickAsUser(session.page, '.editor-pane.is-active .tab.is-active .tab-close');
        await waitForRecentFileRow(session, fixturePath);
        await clickAsUser(session.page, '.editor-pane.is-active .recent-clear');
        await clickFoundAsUser(
            session.page,
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"] button')).find(
                    (button) => button.textContent?.trim() === 'Clear History',
                ),
            undefined,
            { description: 'Clear History confirmation' },
        );
        await waitForFunctionInPage(
            session.page,
            () => document.querySelectorAll('.recent-row--data:not(.recent-row--skeleton)').length === 0,
            { timeout: RECENT_ROW_TIMEOUT_MS },
        );
        await clickAsUser(session.page, '.editor-pane.is-active .start-open-panel .open-panel-cta');
        await waitForPdfLoaded(session.page);
        await expectReadingPlace(session, 1, defaultZoomLabel);
    });

    it('closes an outlined PDF with an open note window to Start and reopens it from Recent with only its own outline', async () => {
        const stamp = Date.now();
        const first = await createOutlinePageLabelFixturePdf(`recent-close-outline-a-${stamp}.pdf`, [
            fixtureBookmark('Alpha part', 0),
            fixtureBookmark('Alpha appendix', 3),
        ]);
        const second = await createOutlinePageLabelFixturePdf(`recent-close-outline-b-${stamp}.pdf`, [fixtureBookmark('Beta part', 1)]);
        // File > Open answers with the second fixture, as the native dialog would.
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: () => `e2e-recent-close-outline-${stamp}`,
            extraEnv: { EVB_E2E_OPEN_DIALOG_PATH: second },
        });
        const { page } = session;
        const readOutline = () =>
            evaluateInPage(page, () =>
                Array.from(document.querySelectorAll<HTMLElement>('.editor-pane.is-active .document-bookmark-item__row'))
                    .filter((row) => row.getBoundingClientRect().width > 0)
                    .map((row) => row.textContent?.trim() ?? ''),
            );

        await openPdfInApp(page, first);
        await waitForViewerInteractive(page);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await expect.poll(readOutline, { timeout: RECENT_OPEN_TIMEOUT_MS }).toEqual(['Alpha part', 'Alpha appendix']);
        await clickAnnotationTool(page, 'Note');
        const notePoint = await page.$eval('.editor-pane.is-active .page_container[data-page="1"]', (element) => {
            const rect = element.getBoundingClientRect();
            return { x: rect.x + rect.width * 0.3, y: rect.y + rect.height * 0.35 };
        });
        await page.mouse.click(notePoint.x, notePoint.y);
        await page.waitForSelector('textarea.note-window__textarea', { visible: true });
        await page.keyboard.type('Open while the tab closes');

        await clickAsUser(page, '.editor-pane.is-active .tab.is-active .tab-close');
        await clickFoundAsUser(
            page,
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"] button')).find(
                    (button) => button.textContent?.trim() === 'Discard changes',
                ),
            undefined,
            { description: 'Discard changes in the dirty-close dialog' },
        );
        await waitForFunctionInPage(
            page,
            (source: string) => {
                const row = document.querySelector<HTMLElement>('.recent-row--data:not(.recent-row--skeleton)');
                return row?.dataset.recentSource === source && row.dataset.recentOpenActionable === 'true';
            },
            { timeout: RECENT_ROW_TIMEOUT_MS },
            first,
        );
        // The closed document takes its note window with it.
        await waitForNoOpenNoteWindows(page);

        await clickRecentFile(session, first);
        await waitForRecentPdfOpen(session, first);
        await waitForViewerInteractive(page);
        await waitForToolbarCurrentPage(page, 1);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await expect.poll(readOutline, { timeout: RECENT_OPEN_TIMEOUT_MS }).toEqual(['Alpha part', 'Alpha appendix']);
        await waitForNoOpenNoteWindows(page);

        await activateMenuItemAsUser(page, { accelerator: 'CmdOrCtrl+O' });
        await waitForActiveDocumentSource(page, second);
        await waitForPdfLoaded(page);
        await waitForViewerInteractive(page);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await expect.poll(readOutline, { timeout: RECENT_OPEN_TIMEOUT_MS }).toEqual(['Beta part']);
    });
});

const djvuFixture = resolveDjvuFixturePath({
    corpusFixturePath: resolve(process.cwd(), 'tests', 'fixtures', 'djvu', 'sources', 'browser-tiff-5-pages.djvu'),
});
const runDjvuRecentOrSkip = selectFixtureDescribe(describe, djvuFixture);

runDjvuRecentOrSkip('Electron E2E - Recent DjVu Files', () => {
    const sessionName = `e2e-recent-djvu-files-${Date.now()}`;

    const sessionFixture = createElectronE2ESessionFixture({ sessionName });

    it('distinguishes an unavailable PDF from its adjacent same-name DjVu after restart', async () => {
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }
        const stem = 'An Introduction to Historical Linguistics';
        const source = createFixturePath(`sources/${stem}.djvu`);
        const output = createFixturePath(`exports/${stem}.pdf`);
        mkdirSync(dirname(source), { recursive: true });
        mkdirSync(dirname(output), { recursive: true });
        copyFileSync(djvuFixture.path, source);
        await createScannedTextFixturePdf(`exports/${stem}.pdf`, 'EVB OUTPUT');
        let session = sessionFixture.getSession();
        await openDjvuInApp(session.page, source);
        await openPdfInApp(session.page, output);
        unlinkSync(output);
        session = await sessionFixture.restart({ clean: false });
        await waitForRecentFileRow(session, source);
        await waitForStartupOverlayRemoved(session);
        const recentButtons = () =>
            evaluateInPage(session.page, () =>
                Array.from(
                    document.querySelectorAll<HTMLElement>('.workspace-host[data-workspace-active="true"] .recent-open'),
                    (button) => ({
                        path: button.closest<HTMLElement>('.recent-row')?.dataset.recentSource,
                        unavailable: button.innerText.includes('Unavailable'),
                    }),
                ),
            );
        expect(await recentButtons()).toEqual([
            { path: output, unavailable: true },
            { path: source, unavailable: false },
        ]);
        await clickRecentFile(session, output);
        await waitForFunctionInPage(
            session.page,
            (name: string) => document.body.innerText.includes(`"${name}" could not be found and was removed from recent files`),
            { timeout: RECENT_OPEN_TIMEOUT_MS },
            `${stem}.pdf`,
        );
        await expect.poll(recentButtons).toEqual([{ path: source, unavailable: false }]);
        await clickRecentFile(session, source);
        await waitForRecentDjvuOpen(session, source);
        await waitForActiveDocumentSource(session.page, source);
    });

    it('opens a persisted recent DjVu after restarting Electron', async () => {
        let session = sessionFixture.getSession();
        if (!djvuFixture.path) {
            throw new Error(djvuFixture.reason);
        }

        await openDjvuInApp(session.page, djvuFixture.path, 90_000);
        await waitForDjvuLoaded(session.page, 90_000);
        session = await sessionFixture.restart({ clean: false });

        await assertRecentListStaysStableBeforeOpen(session, djvuFixture.path);
        await clickRecentFile(session, djvuFixture.path);
        await waitForRecentDjvuOpen(session, djvuFixture.path);
    });
});
