import { beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { delay } from 'es-toolkit/promise';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { createLargeScannedFixturePdf, resolvePathFixtureAvailability } from '@tests/e2e/electron/helpers/fixtures';
import type { IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import type { IE2EWindow } from '@tests/e2e/electron/helpers/e2EWindow';
import { openPdfInApp } from '@tests/e2e/electron/helpers/viewerCore';
import { callWorkspaceCommand, getWorkspaceToolbarSnapshot, requireWorkspaceCommand } from '@tests/e2e/electron/helpers/workspaceExpose';
import type { IPdfRenderTraceEntry } from '@contracts/pdfDiagnostics';
import type { IEvbTestApi } from '@app/types/evbTestApi';
import { enablePdfDiagnosticSession } from '@tests/e2e/electron/helpers/pdfDiagnosticSession';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';

const PAGE_JUMP_PDF_ENV_VAR = 'EVB_E2E_PAGE_JUMP_PDF_PATH';
const PAGE_JUMP_PDF_OVERRIDE = process.env[PAGE_JUMP_PDF_ENV_VAR]?.trim() ?? null;
const GENERATED_PAGE_JUMP_PAGE_COUNT = 431;
const TRACE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-page-100-jump-trace.json');
const NEXT_PREV_TRACE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-next-prev-10-to-7-trace.json');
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

function writeTraceArtifact(payload: unknown, outputPath = TRACE_OUTPUT_PATH) {
    mkdirSync(dirname(outputPath), { recursive: true });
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
    await enablePdfDiagnosticSession(session.page, { render: true });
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

async function collectTrace(session: IElectronE2ESession) {
    return session.page.evaluate(() => {
        const traceWindow = window as IE2EWindow & { __getPdfRenderTrace?: () => IPdfRenderTraceEntry[] };
        return traceWindow.__getPdfRenderTrace?.() ?? [];
    });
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
        { timeout: 10_000 },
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
                    return { feedback: 'rendered' };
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
            { timeout },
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

async function jumpToPageAndWaitForCanvas(session: IElectronE2ESession, pageNumber: number) {
    await session.page.waitForFunction(() => Boolean(document.querySelector('#pdf-viewer')), { timeout: 15_000 });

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
    await clickAsUser(session.page, '.page-controls-inline-input', { count: 3 });
    await session.page.keyboard.type(String(pageNumber));
    await session.page.keyboard.press('Enter');

    await delay(1_000);
}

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
    });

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
                { timeout: 15_000 },
            );
        }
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
            }

            for (let pageNumber = 9; pageNumber >= 7; pageNumber -= 1) {
                await clickPageNavigationButton(session, 'Previous Page');
                await waitForToolbarCurrentPage(session, pageNumber);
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
    });
});
