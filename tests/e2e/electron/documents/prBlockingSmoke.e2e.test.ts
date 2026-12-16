import { afterAll, describe, expect, it } from 'vitest';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import type { TDocumentRef } from '@contracts/documentRef';
import {
    cleanupRunFixtures,
    createLargeScannedFixturePdf,
    createMultiPageTextFixturePdf,
    readPdfPageSnapshots,
} from '@tests/e2e/electron/helpers/fixtures';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { getActiveWorkspaceWorkingCopyPath, readDocumentBytes } from '@tests/e2e/electron/helpers/electronApiHelpers';
import {
    openPdfInApp,
    waitForActiveDocumentSource,
    waitForPdfLoaded,
    waitForToolbarCurrentPage,
    waitForWorkspaceHistorySettled,
} from '@tests/e2e/electron/helpers/viewerCore';
import {
    getWorkspaceToolbarSnapshot,
    requireWorkspaceCommand,
    waitForWorkspaceToolbarSnapshot,
} from '@tests/e2e/electron/helpers/workspaceExpose';
import { evaluateInPage, waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import type { IE2EWindow } from '@tests/e2e/electron/helpers/e2EWindow';
import { disablePdfDiagnosticSession, enablePdfDiagnosticSession } from '@tests/e2e/electron/helpers/pdfDiagnosticSession';
import { installCommittedSurfaceSampler, stopCommittedSurfaceSampler } from '@tests/e2e/electron/helpers/viewerCommittedSurfaceContract';
import { findMissingVisualFrames } from '@tests/e2e/electron/helpers/viewerVirtualizationContract';
import { resolveClockwiseRotationDelta } from '@tests/e2e/electron/helpers/resolveClockwiseRotationDelta';

const PR_BLOCKING_SMOKE_TIMEOUT_MS = 90_000;

const PR_BLOCKING_FIXTURE_OWNER = 'pr-blocking-smoke';

interface IPdfRenderTraceEntrySnapshot {
    event: string;
    payload: Record<string, unknown>;
}

interface IPdfRenderTraceReaderWindow extends Window {
    __getPdfRenderTrace?: () => IPdfRenderTraceEntrySnapshot[];
}

async function startPdfRenderTrace(page: Parameters<typeof installCommittedSurfaceSampler>[0]) {
    await enablePdfDiagnosticSession(page, { render: true });
}

async function stopPdfRenderTrace(page: Parameters<typeof installCommittedSurfaceSampler>[0]) {
    const entries = await evaluateInPage(page, () => {
        const traceWindow = window as IPdfRenderTraceReaderWindow;
        return traceWindow.__getPdfRenderTrace?.() ?? [];
    });
    await disablePdfDiagnosticSession(page);
    return entries;
}

async function collectPdfStageDiagnostics(page: Parameters<typeof installCommittedSurfaceSampler>[0]) {
    return evaluateInPage(page, () => {
        const toolbar = (window as IE2EWindow).__evbTestApi?.getActiveToolbarSnapshot?.() ?? null;
        const host = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]');
        const viewport = host?.querySelector<HTMLElement>('#pdf-viewer') ?? null;
        const chassis = host?.querySelector<HTMLElement>('.document-viewer-chassis') ?? null;
        const traceWindow = window as IPdfRenderTraceReaderWindow;
        const renderTrace = traceWindow.__getPdfRenderTrace?.() ?? [];
        return {
            devicePixelRatio: window.devicePixelRatio,
            toolbar,
            host: host
                ? {
                      attributes: Object.fromEntries(Array.from(host.attributes).map((attribute) => [attribute.name, attribute.value])),
                      text: host.textContent?.trim().slice(0, 300) ?? '',
                  }
                : null,
            viewport: viewport
                ? {
                      attributes: Object.fromEntries(Array.from(viewport.attributes).map((attribute) => [attribute.name, attribute.value])),
                      clientHeight: viewport.clientHeight,
                      clientWidth: viewport.clientWidth,
                      scrollHeight: viewport.scrollHeight,
                      scrollLeft: viewport.scrollLeft,
                      scrollTop: viewport.scrollTop,
                      scrollWidth: viewport.scrollWidth,
                  }
                : null,
            chassis: chassis
                ? Object.fromEntries(Array.from(chassis.attributes).map((attribute) => [attribute.name, attribute.value]))
                : null,
            pages: Array.from(viewport?.querySelectorAll<HTMLElement>('.page_container') ?? []).map((pageContainer) => {
                const rect = pageContainer.getBoundingClientRect();
                const canvas = pageContainer.querySelector<HTMLCanvasElement>('.page_canvas canvas');
                return {
                    page: pageContainer.dataset.page ?? null,
                    classes: pageContainer.className,
                    height: rect.height,
                    top: rect.top,
                    width: rect.width,
                    hasSkeleton: pageContainer.querySelector('.document-page-skeleton') !== null,
                    canvas: canvas
                        ? {
                              height: canvas.height,
                              width: canvas.width,
                          }
                        : null,
                };
            }),
            layers: Array.from(
                viewport?.querySelectorAll<HTMLElement>(
                    '.page_container:not(.page_container--buffered) :is(.text-layer, .textLayer, .annotation-layer, .annotationLayer, .annotation-editor-layer, .annotationEditorLayer)',
                ) ?? [],
            ).map((layer) => {
                const owner = layer.closest<HTMLElement>('.page_container');
                const layerRect = layer.getBoundingClientRect();
                const ownerRect = owner?.getBoundingClientRect() ?? null;
                return {
                    className: layer.className,
                    page: owner?.dataset.page ?? null,
                    rect: {
                        bottom: layerRect.bottom,
                        height: layerRect.height,
                        left: layerRect.left,
                        right: layerRect.right,
                        top: layerRect.top,
                        width: layerRect.width,
                    },
                    ownerRect: ownerRect
                        ? {
                              bottom: ownerRect.bottom,
                              height: ownerRect.height,
                              left: ownerRect.left,
                              right: ownerRect.right,
                              top: ownerRect.top,
                              width: ownerRect.width,
                          }
                        : null,
                };
            }),
            viewportAuthorityTrace: renderTrace.filter(
                (entry) =>
                    entry.event.startsWith('viewport-session-') ||
                    entry.event.startsWith('navigation-') ||
                    entry.event.startsWith('workspace-'),
            ),
            renderTrace: renderTrace.slice(-60),
        };
    });
}

async function runPdfDiagnosticStage<T>(
    page: Parameters<typeof installCommittedSurfaceSampler>[0],
    stage: string,
    operation: () => Promise<T>,
): Promise<T> {
    console.info(`[pdf-stage:start] ${stage}`);
    try {
        // The operation owns its timeout. Racing it against a second timer leaves
        // the operation running after this wrapper rejects, so fixture cleanup can
        // delete its input while the leaked open is still retrying.
        const result = await operation();
        console.info(`[pdf-stage:done] ${stage}`);
        return result;
    } catch (error) {
        const failedAt = new Date().toISOString();
        const containedErrors =
            error instanceof AggregateError
                ? error.errors.map((containedError, index) => `; contained ${String(index + 1)}: ${String(containedError)}`).join('')
                : '';
        const diagnostics = await collectPdfStageDiagnostics(page).catch((diagnosticError) => ({
            diagnosticError: String(diagnosticError),
        }));
        throw new Error(
            `[pdf-stage:failed] ${stage} at ${failedAt}: ${String(error)}${containedErrors}; diagnostics=${JSON.stringify(diagnostics)}`,
            { cause: error },
        );
    }
}

async function waitForVisuallyPresentedPdfPage(page: Parameters<typeof installCommittedSurfaceSampler>[0], pageNumber: number) {
    await waitForFunctionInPage(
        page,
        (targetPage: number) => {
            const viewer = document.querySelector<HTMLElement>(
                '.editor-pane.is-active .workspace-host[data-workspace-active="true"] #pdf-viewer',
            );
            const target = viewer?.querySelector<HTMLElement>(`.page_container[data-page="${String(targetPage)}"]`) ?? null;
            const canvas = target?.querySelector<HTMLCanvasElement>('.page_canvas canvas') ?? null;
            if (
                !viewer ||
                !target ||
                !canvas ||
                canvas.width <= 0 ||
                canvas.height <= 0 ||
                target.querySelector('.document-page-skeleton') !== null ||
                window.getComputedStyle(viewer).visibility === 'hidden' ||
                window.getComputedStyle(target).visibility === 'hidden'
            ) {
                return false;
            }
            const viewerRect = viewer.getBoundingClientRect();
            const targetRect = target.getBoundingClientRect();
            const intersectionLeft = Math.max(viewerRect.left, targetRect.left);
            const intersectionRight = Math.min(viewerRect.right, targetRect.right);
            const intersectionTop = Math.max(viewerRect.top, targetRect.top);
            const intersectionBottom = Math.min(viewerRect.bottom, targetRect.bottom);
            if (intersectionRight <= intersectionLeft || intersectionBottom <= intersectionTop) {
                return false;
            }
            const topmost = document.elementFromPoint(
                intersectionLeft + (intersectionRight - intersectionLeft) / 2,
                intersectionTop + (intersectionBottom - intersectionTop) / 2,
            );
            return topmost?.closest('.page_container') === target;
        },
        { timeout: PR_BLOCKING_SMOKE_TIMEOUT_MS },
        pageNumber,
    );
}

async function readManagedPdfOpeningGeometry(page: Parameters<typeof evaluateInPage>[0], workingCopyPath: TDocumentRef) {
    return evaluateInPage(
        page,
        async (path: TDocumentRef) => {
            const readOpeningGeometry = (window as IE2EWindow).electronAPI?.documentFiles?.getPdfOpeningGeometry;
            if (!readOpeningGeometry) {
                throw new Error('electronAPI PDF opening geometry capability is unavailable');
            }
            return readOpeningGeometry(path);
        },
        workingCopyPath,
    );
}

async function waitForManagedPdfRotation(
    page: Parameters<typeof evaluateInPage>[0],
    workingCopyPath: string,
    expectedRotation: number,
    timeoutMs = PR_BLOCKING_SMOKE_TIMEOUT_MS,
) {
    const deadline = Date.now() + timeoutMs;
    let rotation: number | null = null;
    while (rotation !== expectedRotation) {
        rotation = (await readPdfPageSnapshots(await readDocumentBytes(page, workingCopyPath)))[0]?.rotation ?? null;
        if (Date.now() >= deadline) {
            throw new Error(`Timed out waiting for persisted PDF rotation ${expectedRotation}; last observed ${String(rotation)}`);
        }
        await new Promise((resolve) => setTimeout(resolve, 100));
    }
    return rotation;
}

async function waitForAnimationFrames(_page: Parameters<typeof installCommittedSurfaceSampler>[0], frameCount = 12) {
    // Occluded Electron renderers can throttle requestAnimationFrame to roughly
    // one callback per second. A host-side settle avoids leaving a pending CDP
    // evaluation that serializes every later page command behind that throttle.
    await new Promise((resolve) => setTimeout(resolve, Math.max(2_000, frameCount * 100)));
}

describe('Electron E2E - PR Blocking Smoke', () => {
    const sessionFixture = createElectronE2ESessionFixture({
        restartBeforeEach: false,
        sessionName: 'e2e-pr-blocking-smoke',
        timeoutMs: PR_BLOCKING_SMOKE_TIMEOUT_MS,
    });
    afterAll(() => cleanupRunFixtures(PR_BLOCKING_FIXTURE_OWNER));

    it('opens a PDF, persists a real IPC rotation, and navigates the viewer', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: 'e2e-pr-blocking-rotation-navigation',
        });

        const fixturePath = await createMultiPageTextFixturePdf('pr-blocking-smoke.pdf', 3);
        await runPdfDiagnosticStage(session.page, 'rotation:open-pdf', () =>
            openPdfInApp(session.page, fixturePath, PR_BLOCKING_SMOKE_TIMEOUT_MS),
        );
        await runPdfDiagnosticStage(session.page, 'rotation:wait-loaded', () =>
            waitForPdfLoaded(session.page, PR_BLOCKING_SMOKE_TIMEOUT_MS),
        );
        await runPdfDiagnosticStage(session.page, 'rotation:wait-initial-toolbar', () =>
            waitForWorkspaceToolbarSnapshot(
                session.page,
                {
                    hasPdf: true,
                    currentPage: 1,
                    minTotalPages: 3,
                },
                { timeoutMs: PR_BLOCKING_SMOKE_TIMEOUT_MS },
            ),
        );

        const workingCopyPath = await runPdfDiagnosticStage(session.page, 'rotation:resolve-working-copy', () =>
            getActiveWorkspaceWorkingCopyPath(session.page),
        );
        const persistedBeforeRotation = await readManagedPdfOpeningGeometry(session.page, workingCopyPath);
        expect(persistedBeforeRotation).not.toBeNull();
        const rotationDelta = resolveClockwiseRotationDelta(persistedBeforeRotation?.rotation ?? 0, 90);
        if (rotationDelta !== 0) {
            const surfaceRevisionBeforeRotation = await evaluateInPage(
                session.page,
                () =>
                    document.querySelector<HTMLElement>(
                        '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .document-viewer-chassis',
                    )?.dataset.openSurfaceDocumentRevision ?? null,
            );
            await runPdfDiagnosticStage(session.page, 'rotation:persist-workspace-mutation', () =>
                requireWorkspaceCommand(session.page, 'handleRotateCw', [[1]]),
            );
            await runPdfDiagnosticStage(session.page, 'rotation:wait-workspace-reload', () =>
                waitForFunctionInPage(
                    session.page,
                    (previousRevision: string | null) => {
                        const chassis = document.querySelector<HTMLElement>(
                            '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .document-viewer-chassis',
                        );
                        const viewer = document.querySelector<HTMLElement>(
                            '.editor-pane.is-active .workspace-host[data-workspace-active="true"] #pdf-viewer',
                        );
                        const toolbar = (window as IE2EWindow).__evbTestApi?.getActiveToolbarSnapshot?.();
                        return Boolean(
                            chassis &&
                            chassis.dataset.openSurfaceDocumentRevision !== previousRevision &&
                            chassis.dataset.openSurfacePresentation === 'committed' &&
                            viewer?.dataset.openSurfacePhase === 'ready' &&
                            toolbar &&
                            toolbar.currentPage === 1 &&
                            !toolbar.isPageOperationInProgress,
                        );
                    },
                    { timeout: PR_BLOCKING_SMOKE_TIMEOUT_MS },
                    surfaceRevisionBeforeRotation,
                ),
            );
        }
        const persistedRotation = await runPdfDiagnosticStage(session.page, 'rotation:wait-persisted-bytes', () =>
            waitForManagedPdfRotation(session.page, workingCopyPath, 90),
        );
        expect(persistedRotation).toBe(90);
        // The revision commits before the bounded managed-shape import finishes.
        // Let that post-mutation refresh settle before issuing a page command,
        // otherwise it can legitimately restore the reload anchor on page 1.
        await waitForAnimationFrames(session.page, 10);

        // Adjacent-page prefetch is opportunistic. Requiring page 2 to have a
        // canvas before navigation made this smoke wait forever whenever the
        // authoritative visible render correctly won the scheduling race.
        // The contract is that navigation itself promotes page 2 to required
        // demand and reaches a committed visual, whether or not it was warm.

        await runPdfDiagnosticStage(session.page, 'rotation:set-actual-size', () =>
            requireWorkspaceCommand(session.page, 'handleActualSize'),
        );
        await runPdfDiagnosticStage(session.page, 'rotation:wait-actual-size', () =>
            waitForWorkspaceToolbarSnapshot(session.page, { zoomMode: 'custom' }, { timeoutMs: PR_BLOCKING_SMOKE_TIMEOUT_MS }),
        );
        expect((await getWorkspaceToolbarSnapshot(session.page))?.zoomMode).toBe('custom');

        await installCommittedSurfaceSampler(session.page);
        await startPdfRenderTrace(session.page);
        let navigationSurfaceTrace: Awaited<ReturnType<typeof stopCommittedSurfaceSampler>> = { frames: [] };
        let navigationRenderTrace: IPdfRenderTraceEntrySnapshot[] = [];
        try {
            await runPdfDiagnosticStage(session.page, 'rotation:navigate-next', () =>
                requireWorkspaceCommand(session.page, 'handleGoToPage', [2]),
            );
            await runPdfDiagnosticStage(session.page, 'rotation:wait-page-2-toolbar', () => waitForToolbarCurrentPage(session.page, 2));
            await runPdfDiagnosticStage(session.page, 'rotation:set-fit-width', () =>
                requireWorkspaceCommand(session.page, 'handleFitWidth'),
            );
            await runPdfDiagnosticStage(session.page, 'rotation:wait-fit-width', () =>
                waitForWorkspaceToolbarSnapshot(session.page, { zoomMode: 'fit-width' }, { timeoutMs: PR_BLOCKING_SMOKE_TIMEOUT_MS }),
            );

            await runPdfDiagnosticStage(session.page, 'rotation:wait-page-2-snapshot', () =>
                waitForWorkspaceToolbarSnapshot(
                    session.page,
                    {
                        hasPdf: true,
                        currentPage: 2,
                        minTotalPages: 3,
                    },
                    { timeoutMs: PR_BLOCKING_SMOKE_TIMEOUT_MS },
                ),
            );
            await runPdfDiagnosticStage(session.page, 'rotation:wait-page-2-visual', () =>
                waitForVisuallyPresentedPdfPage(session.page, 2),
            );
            await waitForAnimationFrames(session.page, 10);
        } finally {
            navigationSurfaceTrace = await stopCommittedSurfaceSampler(session.page);
            navigationRenderTrace = await stopPdfRenderTrace(session.page);
        }
        expect(
            findMissingVisualFrames(navigationSurfaceTrace.frames),
            JSON.stringify({
                frames: navigationSurfaceTrace.frames,
                renderTrace: navigationRenderTrace,
            }),
        ).toEqual([]);
        expect((await getWorkspaceToolbarSnapshot(session.page))?.zoomMode).toBe('fit-width');
    });

    it('keeps Recent actionable across document-tab close and reopen', async () => {
        const session = await sessionFixture.restart({
            clean: true,
            sessionName: 'e2e-pr-blocking-recent-close-reopen',
        });

        const client = await session.page.createCDPSession();
        const rendererExceptions: string[] = [];
        await client.send('Runtime.enable');
        client.on('Runtime.exceptionThrown', (event) => {
            rendererExceptions.push(event.exceptionDetails.exception?.description ?? event.exceptionDetails.text);
        });

        try {
            const fixturePath = await createLargeScannedFixturePdf('pr-blocking-recent-close-reopen.pdf', 3, 0, 1, {
                runOwner: PR_BLOCKING_FIXTURE_OWNER,
            });
            await openPdfInApp(session.page, fixturePath, PR_BLOCKING_SMOKE_TIMEOUT_MS);
            await waitForPdfLoaded(session.page, PR_BLOCKING_SMOKE_TIMEOUT_MS);
            const defaultView = await getWorkspaceToolbarSnapshot(session.page);
            await requireWorkspaceCommand(session.page, 'handleFitHeight');
            await waitForFunctionInPage(
                session.page,
                () => (window as IE2EWindow).__evbTestApi?.getActiveToolbarSnapshot?.()?.zoomMode === 'fit-height',
                { timeout: PR_BLOCKING_SMOKE_TIMEOUT_MS },
            );
            await requireWorkspaceCommand(session.page, 'handleToggleSidebar');
            await waitForWorkspaceToolbarSnapshot(session.page, { showSidebar: true }, { timeoutMs: PR_BLOCKING_SMOKE_TIMEOUT_MS });
            await clickAsUser(session.page, '.tab-list .tab.is-active .tab-close');
            await waitForFunctionInPage(
                session.page,
                (targetSourcePath: string) =>
                    Array.from(document.querySelectorAll<HTMLElement>('.recent-row--data:not(.recent-row--skeleton)')).some(
                        (row) => row.dataset.recentOpenActionable === 'true' && row.dataset.recentSource === targetSourcePath,
                    ),
                { timeout: PR_BLOCKING_SMOKE_TIMEOUT_MS },
                fixturePath,
            );
            await clickFoundAsUser(
                session.page,
                (targetSourcePath: string) =>
                    Array.from(document.querySelectorAll<HTMLElement>('.recent-row--data:not(.recent-row--skeleton)'))
                        .find(
                            (candidate) =>
                                candidate.dataset.recentOpenActionable === 'true' && candidate.dataset.recentSource === targetSourcePath,
                        )
                        ?.querySelector<HTMLButtonElement>('button.recent-open'),
                fixturePath,
                { description: `recent open button for ${fixturePath}` },
            );
            await waitForActiveDocumentSource(session.page, fixturePath, PR_BLOCKING_SMOKE_TIMEOUT_MS);
            await waitForWorkspaceHistorySettled(session.page, PR_BLOCKING_SMOKE_TIMEOUT_MS);
            await waitForPdfLoaded(session.page, PR_BLOCKING_SMOKE_TIMEOUT_MS);
            await waitForWorkspaceToolbarSnapshot(session.page, { showSidebar: false }, { timeoutMs: PR_BLOCKING_SMOKE_TIMEOUT_MS });
            // Restoration is off by default; reopening starts at page 1 with
            // the default zoom and a closed sidebar.
            const reopenedView = await getWorkspaceToolbarSnapshot(session.page);
            expect(reopenedView?.zoomMode).toBe('fit-width');
            expect(reopenedView?.currentPage).toBe(1);
            expect(reopenedView?.effectiveZoom).toBe(defaultView?.effectiveZoom);
            expect(rendererExceptions).toEqual([]);
        } catch (error) {
            throw new Error(`${String(error)}; rendererExceptions=${JSON.stringify(rendererExceptions)}`);
        } finally {
            await client.detach();
        }
    });
});
