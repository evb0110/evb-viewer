import type { Page } from 'puppeteer-core';
import { mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { delay } from 'es-toolkit/promise';
import {
    createBlankFixturePdf,
    createAnnotationFidelityFixtureBytes,
    readAnnotationFidelitySnapshot,
    readPdfAnnotationSummary,
} from '@tests/e2e/electron/helpers/fixtures';
import { evaluateInPage, waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import { runDesktopQpdfWasm } from '@electron/native-tools/qpdfWasmWorkerClient';
import { clickAnnotationTool, setAnnotationColor, selectAllFocusedAnnotationText } from '@tests/e2e/electron/helpers/viewerAnnotations';
import {
    clickToolbarButtonWhenEnabled,
    openPdfInApp,
    saveViaWindowHandle,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import {
    callWorkspaceCommand,
    getWorkspaceToolbarSnapshot,
    readWorkspaceStateValues,
    waitForWorkspaceToolbarIdle,
} from '@tests/e2e/electron/helpers/workspaceExpose';

interface IRendererErrorTracker {
    errors: string[];
    detach: () => void;
}

interface IManagedShapeDebugShape {
    annotationId?: string | null;
    height?: number;
    id: string;
    pageIndex?: number;
    points?: Array<{
        x: number;
        y: number;
    }>;
    source?: string;
    stableKey?: string | null;
    strokeWidth?: number;
    strokes?: Array<
        Array<{
            x: number;
            y: number;
        }>
    >;
    type?: string;
    width?: number;
    x?: number;
    y?: number;
}

function createRendererErrorTracker(page: Page): IRendererErrorTracker {
    const errors: string[] = [];

    const onConsole = (message: { type: () => string; text: () => string }) => {
        const text = message.text();
        if (message.type() !== 'error') {
            return;
        }

        if (text.includes('[renderer-guard]') || text.includes('Unhandled window error')) {
            errors.push(text);
        }
    };

    const onPageError = (error: unknown) => {
        const detail = error instanceof Error ? error.message : String(error);
        errors.push(`pageerror:${detail}`);
    };

    page.on('console', onConsole);
    page.on('pageerror', onPageError);

    return {
        errors,
        detach: () => {
            page.off('console', onConsole);
            page.off('pageerror', onPageError);
        },
    };
}

async function waitForShapeCount(page: Page, expectedCount: number) {
    await waitForFunctionInPage(
        page,
        (count: number) => {
            const isVisibleHost = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 100 && rect.height > 100;
            };
            const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter(isVisibleHost);
            const activeHost = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const host = activeHost && visibleHosts.includes(activeHost) ? activeHost : visibleHosts.length === 1 ? visibleHosts[0] : null;
            const shapes = host?.querySelectorAll('.pdf-annotation-editor-layer g[data-annotation-kind="shape"][data-annotation-id]') ?? [];
            return shapes.length === count;
        },
        { timeout: 20_000 },
        expectedCount,
    );
}

async function waitForShapeSidebarCount(page: Page, expectedCount: number) {
    await waitForFunctionInPage(
        page,
        (count: number) => {
            const isVisible = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 0 && rect.height > 0;
            };
            const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter(isVisible);
            const activeHost = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const host = activeHost && visibleHosts.includes(activeHost) ? activeHost : visibleHosts.length === 1 ? visibleHosts[0] : null;
            const shapeItems = Array.from(host?.querySelectorAll<HTMLElement>('.notes-list .note-item') ?? []).filter(isVisible);
            return shapeItems.length === count;
        },
        { timeout: 20_000 },
        expectedCount,
    );
}

async function waitForAnnotationSubtypeCountOnDisk(filePath: string, subtype: string, expectedCount: number, timeoutMs = 10_000) {
    const startedAt = Date.now();

    while (Date.now() - startedAt < timeoutMs) {
        const summary = await readPdfAnnotationSummary(filePath);
        if ((summary.bySubtype[subtype] ?? 0) === expectedCount) {
            return summary;
        }
        await delay(250);
    }

    return readPdfAnnotationSummary(filePath);
}

async function waitForLineCountOnDisk(filePath: string, expectedCount: number, timeoutMs = 10_000) {
    return waitForAnnotationSubtypeCountOnDisk(filePath, 'Line', expectedCount, timeoutMs);
}

async function dragLineSegment(
    page: Page,
    segment: {
        start: {
            x: number;
            y: number;
        };
        end: {
            x: number;
            y: number;
        };
    },
    pageNumber = 1,
) {
    await dragInkStrokeWithMouse(page, [segment.start, segment.end], pageNumber, 'Line');
}

async function dragInkStrokeWithMouse(
    page: Page,
    points: ReadonlyArray<{
        x: number;
        y: number;
    }>,
    pageNumber = 1,
    tool: 'Draw' | 'Line' | 'Arrow' = 'Draw',
) {
    await clickAnnotationTool(page, tool);
    await waitForViewerInteractive(page);
    await waitForFunctionInPage(
        page,
        (targetPageNumber: number) => {
            const isVisibleHost = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 100 && rect.height > 100;
            };
            const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter(isVisibleHost);
            const activeHost = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const host = activeHost && visibleHosts.includes(activeHost) ? activeHost : visibleHosts.length === 1 ? visibleHosts[0] : null;
            const overlay =
                host?.querySelector<SVGElement>(`.page_container[data-page="${targetPageNumber}"] .pdf-annotation-editor-layer`) ?? null;
            return Boolean(overlay);
        },
        { timeout: 10_000 },
        pageNumber,
    );

    const clientPoints = await evaluateInPage(
        page,
        async ({
            targetPageNumber,
            ratios,
        }: {
            targetPageNumber: number;
            ratios: ReadonlyArray<{
                x: number;
                y: number;
            }>;
        }) => {
            const isVisibleHost = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 100 && rect.height > 100;
            };
            const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter(isVisibleHost);
            const activeHost = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const host = activeHost && visibleHosts.includes(activeHost) ? activeHost : visibleHosts.length === 1 ? visibleHosts[0] : null;
            const overlay =
                host?.querySelector<SVGElement>(`.page_container[data-page="${targetPageNumber}"] .pdf-annotation-editor-layer`) ?? null;
            if (!overlay || ratios.length < 2) {
                return null;
            }

            const pageContainer = overlay.closest<HTMLElement>('.page_container');
            pageContainer?.scrollIntoView({
                block: 'center',
                inline: 'center',
            });
            await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));

            const scrollViewport = overlay.closest<HTMLElement>('[data-document-viewer-chassis-viewport], .pdfViewer');
            if (pageContainer && scrollViewport && host) {
                const pageRect = overlay.getBoundingClientRect();
                const hostRect = host.getBoundingClientRect();
                const visibleTop = Math.max(hostRect.top, 24);
                const visibleBottom = Math.min(hostRect.bottom, window.innerHeight - 24);
                if (visibleBottom > visibleTop) {
                    const targetY = pageRect.top + pageRect.height * (ratios[0]?.y ?? 0.5);
                    scrollViewport.scrollTop += targetY - (visibleTop + visibleBottom) / 2;
                    await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
                }
            }

            const rect = overlay.getBoundingClientRect();
            if (rect.width <= 0 || rect.height <= 0) {
                return null;
            }

            return ratios.map((point) => ({
                clientX: rect.left + rect.width * point.x,
                clientY: rect.top + rect.height * point.y,
            }));
        },
        {
            targetPageNumber: pageNumber,
            ratios: [...points],
        },
    );

    if (!clientPoints || clientPoints.length < 2) {
        throw new Error('Unable to resolve client points for mouse ink stroke');
    }

    const start = clientPoints[0]!;
    await page.mouse.move(start.clientX, start.clientY);
    await page.mouse.down();
    for (const point of clientPoints.slice(1)) {
        await page.mouse.move(point.clientX, point.clientY, { steps: 6 });
    }
    const end = clientPoints[clientPoints.length - 1]!;
    await page.mouse.move(end.clientX, end.clientY);
    await page.mouse.up();
}

async function clickPagePoint(
    page: Page,
    point: {
        x: number;
        y: number;
    },
    pageNumber = 1,
    button: 'left' | 'right' = 'left',
) {
    await clickAnnotationTool(page, 'Select');
    await waitForViewerInteractive(page);
    await waitForFunctionInPage(
        page,
        (targetPageNumber: number) => {
            const isVisibleHost = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 100 && rect.height > 100;
            };
            const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter(isVisibleHost);
            const activeHost = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const host = activeHost && visibleHosts.includes(activeHost) ? activeHost : visibleHosts.length === 1 ? visibleHosts[0] : null;
            const overlay =
                host?.querySelector<SVGElement>(`.page_container[data-page="${targetPageNumber}"] .pdf-annotation-editor-layer`) ?? null;
            return Boolean(overlay);
        },
        { timeout: 10_000 },
        pageNumber,
    );

    const targetPoint = await evaluateInPage(
        page,
        async ({ targetPageNumber, ratioX, ratioY }: { targetPageNumber: number; ratioX: number; ratioY: number }) => {
            const isVisibleHost = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 100 && rect.height > 100;
            };
            const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter(isVisibleHost);
            const activeHost = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const host = activeHost && visibleHosts.includes(activeHost) ? activeHost : visibleHosts.length === 1 ? visibleHosts[0] : null;
            const overlay =
                host?.querySelector<SVGElement>(`.page_container[data-page="${targetPageNumber}"] .pdf-annotation-editor-layer`) ?? null;
            if (!overlay) {
                return null;
            }

            const pageContainer = overlay.closest<HTMLElement>('.page_container');
            pageContainer?.scrollIntoView({
                block: 'center',
                inline: 'center',
            });
            await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));

            const scrollViewport = overlay.closest<HTMLElement>('[data-document-viewer-chassis-viewport], .pdfViewer');
            if (pageContainer && scrollViewport && host) {
                const pageRect = overlay.getBoundingClientRect();
                const hostRect = host.getBoundingClientRect();
                const visibleTop = Math.max(hostRect.top, 24);
                const visibleBottom = Math.min(hostRect.bottom, window.innerHeight - 24);
                if (visibleBottom > visibleTop) {
                    const targetY = pageRect.top + pageRect.height * ratioY;
                    scrollViewport.scrollTop += targetY - (visibleTop + visibleBottom) / 2;
                    await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
                }
            }

            const rect = overlay.getBoundingClientRect();
            if (rect.width <= 0 || rect.height <= 0) {
                return null;
            }

            const clientX = rect.left + rect.width * ratioX;
            const clientY = rect.top + rect.height * ratioY;

            return {
                clientX,
                clientY,
            };
        },
        {
            targetPageNumber: pageNumber,
            ratioX: point.x,
            ratioY: point.y,
        },
    );

    if (!targetPoint) {
        throw new Error('Unable to resolve click target for shape');
    }

    await page.mouse.move(targetPoint.clientX, targetPoint.clientY);
    await page.mouse.click(targetPoint.clientX, targetPoint.clientY, { button });
}

async function waitForNoVisibleInkAtPoints(
    page: Page,
    points: ReadonlyArray<{
        x: number;
        y: number;
    }>,
    pageNumber = 1,
) {
    for (const point of points) {
        await waitForNoVisibleInkAtPoint(page, point, pageNumber);
    }
}

async function deleteSelectedShape(page: Page) {
    await page.keyboard.press('Delete');
}

async function deleteSelectedShapeViaPropertiesPopup(page: Page) {
    const deleteSelector = '.annotation-context-menu .pdf-context-menu__action--danger';
    await waitForFunctionInPage(
        page,
        (selector: string) => {
            const button = document.querySelector<HTMLButtonElement>(selector);
            if (!button) {
                return false;
            }
            const rect = button.getBoundingClientRect();
            const style = window.getComputedStyle(button);
            return !button.disabled && style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 0 && rect.height > 0;
        },
        { timeout: 10_000 },
        deleteSelector,
    );

    const buttonPoint = await page.evaluate(() => {
        const button = document.querySelector<HTMLButtonElement>('.annotation-context-menu .pdf-context-menu__action--danger');
        if (!button) {
            return null;
        }

        const rect = button.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) {
            return null;
        }

        return {
            x: Math.round(rect.left + rect.width / 2),
            y: Math.round(rect.top + rect.height / 2),
        };
    });
    if (!buttonPoint) {
        throw new Error('Delete button in annotation properties popup is not visible');
    }

    await page.mouse.click(buttonPoint.x, buttonPoint.y);
}

async function getToolbarSaveDebugState(page: Page) {
    const state = await evaluateInPage(page, () => {
        const saveButtons = Array.from(document.querySelectorAll<HTMLButtonElement>('button[aria-label]'))
            .map((button) => ({
                label: button.getAttribute('aria-label')?.trim() ?? '',
                disabled: button.disabled || button.getAttribute('aria-disabled') === 'true',
                className: button.className,
                text: button.textContent?.trim() ?? '',
            }))
            .filter((button) => button.label === 'Save' || button.label.startsWith('Save ('));

        const activeTabDirty = Boolean(document.querySelector('.tab.is-active .tab-dirty-dot'));

        return {
            activeTabDirty,
            saveButtons,
        };
    });
    return {
        ...state,
        toolbarSnapshot: await getWorkspaceToolbarSnapshot(page),
    };
}

async function saveViaToolbarButton(page: Page) {
    try {
        await clickToolbarButtonWhenEnabled(page, 'Save', 20_000);
    } catch (error) {
        const state = await getToolbarSaveDebugState(page);
        const detail = error instanceof Error ? error.message : String(error);
        throw new Error(`Save toolbar action was not clickable: ${detail}. State: ${JSON.stringify(state)}`);
    }

    await waitForWorkspaceToolbarIdle(page, { timeoutMs: 20_000 });
    await page.waitForFunction(
        () => {
            const hasPendingToolbarLoading = document.querySelector('.toolbar-btn.is-loading, .save-split-primary.is-loading');
            if (hasPendingToolbarLoading) {
                return false;
            }

            const savingStatuses = Array.from(document.querySelectorAll('.note-window__status, .pdf-annotation-note-window__status'));
            return savingStatuses.length === 0;
        },
        { timeout: 20_000 },
    );
}

async function waitForNoShapeSelectionUi(page: Page) {
    try {
        await waitForFunctionInPage(
            page,
            () => {
                const isVisible = (element: Element | null) => {
                    if (!element) {
                        return false;
                    }
                    const rect = element.getBoundingClientRect();
                    const style = window.getComputedStyle(element);
                    return (
                        style.display !== 'none' &&
                        style.visibility !== 'hidden' &&
                        Number(style.opacity || '1') > 0 &&
                        rect.width > 0 &&
                        rect.height > 0
                    );
                };
                const isVisibleHost = (element: HTMLElement) => {
                    const rect = element.getBoundingClientRect();
                    const style = window.getComputedStyle(element);
                    return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 100 && rect.height > 100;
                };
                const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter(isVisibleHost);
                const activeHost = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
                const host =
                    activeHost && visibleHosts.includes(activeHost) ? activeHost : visibleHosts.length === 1 ? visibleHosts[0] : null;
                const selectionOutline = host?.querySelector('.pdf-annotation-selection-handles');
                const propertiesPopup = document.querySelector('.annotation-properties');
                return !isVisible(selectionOutline ?? null) && !isVisible(propertiesPopup);
            },
            { timeout: 10_000 },
        );
    } catch (error) {
        const state = await evaluateInPage(page, () => {
            const describe = (element: Element | null) => {
                if (!element) {
                    return null;
                }
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return {
                    className: element.getAttribute('class'),
                    display: style.display,
                    visibility: style.visibility,
                    opacity: style.opacity,
                    rect: [rect.left, rect.top, rect.width, rect.height],
                };
            };
            return {
                selectionOutline: describe(document.querySelector('.editor-pane.is-active .pdf-annotation-selection-handles')),
                propertiesPopup: describe(document.querySelector('.annotation-properties')),
                shapeIds: Array.from(
                    document.querySelectorAll('.editor-pane.is-active g[data-annotation-kind="shape"][data-annotation-id]'),
                ).map((element) => element.getAttribute('data-annotation-id')),
                shapeHitTargets: Array.from(
                    document.querySelectorAll(
                        '.editor-pane.is-active g[data-annotation-kind="shape"][data-annotation-id] [data-annotation-hit-target]',
                    ),
                ).length,
            };
        });
        throw new Error(
            `Visible shape selection UI remained: ${JSON.stringify(state)}. ${error instanceof Error ? error.message : String(error)}`,
        );
    }
}

async function waitForShapeSelectionUi(page: Page) {
    await waitForFunctionInPage(
        page,
        () => {
            const isVisibleHost = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 100 && rect.height > 100;
            };
            const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter(isVisibleHost);
            const activeHost = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const host = activeHost && visibleHosts.includes(activeHost) ? activeHost : visibleHosts.length === 1 ? visibleHosts[0] : null;
            return Boolean(
                host?.querySelector('.pdf-annotation-editor-layer g[data-annotation-kind="shape"][data-annotation-id].is-selected'),
            );
        },
        { timeout: 10_000 },
    );
}

async function waitForActiveColorIndicator(page: Page) {
    await waitForFunctionInPage(
        page,
        () => {
            const isVisibleHost = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 100 && rect.height > 100;
            };
            const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter(isVisibleHost);
            const activeHost = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const host = activeHost && visibleHosts.includes(activeHost) ? activeHost : visibleHosts.length === 1 ? visibleHosts[0] : null;
            const swatches = Array.from(host?.querySelectorAll<HTMLButtonElement>('.notes-panel .swatch') ?? []);
            return swatches.some((swatch) => swatch.classList.contains('is-active'));
        },
        { timeout: 10_000 },
    );
}

async function waitForNoVisibleInkAtPoint(
    page: Page,
    point: {
        x: number;
        y: number;
    },
    pageNumber = 1,
) {
    await waitForFunctionInPage(
        page,
        ({ targetPageNumber, ratioX, ratioY }: { targetPageNumber: number; ratioX: number; ratioY: number }) => {
            const isVisibleHost = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 100 && rect.height > 100;
            };
            const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter(isVisibleHost);
            const activeHost = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const host = activeHost && visibleHosts.includes(activeHost) ? activeHost : visibleHosts.length === 1 ? visibleHosts[0] : null;
            const pageContainer = host?.querySelector<HTMLElement>(`.page_container[data-page="${targetPageNumber}"]`) ?? null;
            if (!pageContainer) {
                return false;
            }

            const pageRect = pageContainer.getBoundingClientRect();
            if (pageRect.width <= 0 || pageRect.height <= 0) {
                return false;
            }

            const canvases = Array.from(pageContainer.querySelectorAll<HTMLCanvasElement>('canvas'));
            if (canvases.length === 0) {
                return false;
            }

            const hasVisibleInk = canvases.some((canvas) => {
                const rect = canvas.getBoundingClientRect();
                if (rect.width <= 0 || rect.height <= 0 || canvas.width <= 0 || canvas.height <= 0) {
                    return false;
                }

                const context = canvas.getContext('2d', { willReadFrequently: true });
                if (!context) {
                    return false;
                }

                const scaleX = canvas.width / rect.width;
                const scaleY = canvas.height / rect.height;
                const centerX = Math.round(rect.width * ratioX * scaleX);
                const centerY = Math.round(rect.height * ratioY * scaleY);
                const radius = Math.max(2, Math.round(Math.max(scaleX, scaleY) * 5));
                const startX = Math.max(0, centerX - radius);
                const startY = Math.max(0, centerY - radius);
                const width = Math.min(canvas.width - startX, radius * 2 + 1);
                const height = Math.min(canvas.height - startY, radius * 2 + 1);

                if (width <= 0 || height <= 0) {
                    return false;
                }

                const imageData = context.getImageData(startX, startY, width, height).data;
                for (let index = 0; index < imageData.length; index += 4) {
                    const alpha = imageData[index + 3] ?? 0;
                    if (alpha === 0) {
                        continue;
                    }

                    const red = imageData[index] ?? 0;
                    const green = imageData[index + 1] ?? 0;
                    const blue = imageData[index + 2] ?? 0;
                    const isBlankPagePixel = red >= 248 && green >= 248 && blue >= 248;
                    if (!isBlankPagePixel) {
                        return true;
                    }
                }

                return false;
            });

            const clientX = pageRect.left + pageRect.width * ratioX;
            const clientY = pageRect.top + pageRect.height * ratioY;
            const overlay = pageContainer.querySelector<SVGElement>('.pdf-annotation-editor-layer');
            const isVisibleGhostElement = (element: Element) => {
                if (overlay?.contains(element) || element.closest('.pdf-annotation-editor-layer')) {
                    return false;
                }

                const rect = element.getBoundingClientRect();
                if (
                    rect.width <= 0 ||
                    rect.height <= 0 ||
                    clientX < rect.left - 2 ||
                    clientX > rect.right + 2 ||
                    clientY < rect.top - 2 ||
                    clientY > rect.bottom + 2
                ) {
                    return false;
                }

                const style = window.getComputedStyle(element);
                if (style.display === 'none' || style.visibility === 'hidden' || Number(style.opacity || '1') === 0) {
                    return false;
                }

                if (element instanceof HTMLElement && element.hidden) {
                    return false;
                }

                return true;
            };
            const hasVisibleLayerGhost =
                Array.from(
                    pageContainer.querySelectorAll('.pdf-annotation-editor-layer [data-annotation-id][data-annotation-kind="shape"]'),
                ).some(isVisibleGhostElement) ||
                Array.from(pageContainer.querySelectorAll('.pdf-annotation-editor-layer svg polyline')).some(isVisibleGhostElement) ||
                document.elementsFromPoint(clientX, clientY).some((element) => {
                    if (!(element instanceof Element)) {
                        return false;
                    }

                    const layerElement = element.closest('.pdf-annotation-editor-layer');
                    if (!layerElement || !pageContainer.contains(layerElement) || element === layerElement) {
                        return false;
                    }

                    return (
                        isVisibleGhostElement(element) &&
                        Boolean(element instanceof SVGElement || Boolean(element.closest('[data-annotation-id]')))
                    );
                });

            return !hasVisibleInk && !hasVisibleLayerGhost;
        },
        { timeout: 15_000 },
        {
            targetPageNumber: pageNumber,
            ratioX: point.x,
            ratioY: point.y,
        },
    );
}

async function hasVisibleCanvasInkAtPointWithOverlayHidden(
    page: Page,
    point: {
        x: number;
        y: number;
    },
    pageNumber = 1,
) {
    return evaluateInPage(
        page,
        ({ targetPageNumber, ratioX, ratioY }: { targetPageNumber: number; ratioX: number; ratioY: number }) => {
            const isVisibleHost = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 100 && rect.height > 100;
            };
            const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter(isVisibleHost);
            const activeHost = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const host = activeHost && visibleHosts.includes(activeHost) ? activeHost : visibleHosts.length === 1 ? visibleHosts[0] : null;
            const pageContainer = host?.querySelector<HTMLElement>(`.page_container[data-page="${targetPageNumber}"]`) ?? null;
            if (!pageContainer) {
                return false;
            }

            const overlay = pageContainer.querySelector<SVGElement>('.pdf-annotation-editor-layer');
            const previousDisplay = overlay?.style.display ?? '';
            if (overlay) {
                overlay.style.display = 'none';
            }

            try {
                const canvases = Array.from(pageContainer.querySelectorAll<HTMLCanvasElement>('canvas'));
                return canvases.some((canvas) => {
                    const rect = canvas.getBoundingClientRect();
                    if (rect.width <= 0 || rect.height <= 0 || canvas.width <= 0 || canvas.height <= 0) {
                        return false;
                    }

                    const context = canvas.getContext('2d', { willReadFrequently: true });
                    if (!context) {
                        return false;
                    }

                    const scaleX = canvas.width / rect.width;
                    const scaleY = canvas.height / rect.height;
                    const centerX = Math.round(rect.width * ratioX * scaleX);
                    const centerY = Math.round(rect.height * ratioY * scaleY);
                    const radius = Math.max(4, Math.round(Math.max(scaleX, scaleY) * 8));
                    const startX = Math.max(0, centerX - radius);
                    const startY = Math.max(0, centerY - radius);
                    const width = Math.min(canvas.width - startX, radius * 2 + 1);
                    const height = Math.min(canvas.height - startY, radius * 2 + 1);

                    if (width <= 0 || height <= 0) {
                        return false;
                    }

                    const imageData = context.getImageData(startX, startY, width, height).data;
                    for (let index = 0; index < imageData.length; index += 4) {
                        const alpha = imageData[index + 3] ?? 0;
                        if (alpha === 0) {
                            continue;
                        }

                        const red = imageData[index] ?? 0;
                        const green = imageData[index + 1] ?? 0;
                        const blue = imageData[index + 2] ?? 0;
                        const isBlankPagePixel = red >= 248 && green >= 248 && blue >= 248;
                        if (!isBlankPagePixel) {
                            return true;
                        }
                    }

                    return false;
                });
            } finally {
                if (overlay) {
                    overlay.style.display = previousDisplay;
                }
            }
        },
        {
            targetPageNumber: pageNumber,
            ratioX: point.x,
            ratioY: point.y,
        },
    );
}

async function getManagedShapeDebugState(page: Page) {
    const [domState, shapeResult, deletedAnnotationIds, deletedStableKeys, viewerState] = await Promise.all([
        evaluateInPage(page, () => {
            const isVisibleHost = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 100 && rect.height > 100;
            };
            const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter(isVisibleHost);
            const activeHost = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const host = activeHost && visibleHosts.includes(activeHost) ? activeHost : visibleHosts.length === 1 ? visibleHosts[0] : null;
            const shapeElements = Array.from(
                host?.querySelectorAll<SVGGElement>('.pdf-annotation-editor-layer g[data-annotation-kind="shape"][data-annotation-id]') ??
                    [],
            );
            const shapeHitTestIds = shapeElements.flatMap((shape) => {
                const rect = shape.getBoundingClientRect();
                if (rect.width <= 0 || rect.height <= 0) {
                    return [];
                }
                const hit = document
                    .elementsFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2)
                    .map(
                        (element) =>
                            element
                                .closest<SVGGElement>('g[data-annotation-kind="shape"][data-annotation-id]')
                                ?.getAttribute('data-annotation-id') ?? null,
                    )
                    .find(Boolean);
                return hit ? [hit] : [];
            });
            return {
                hasWorkspace: Boolean(host),
                domShapeCount: shapeElements.length,
                domShapeIds: shapeElements.map((shape) => shape.getAttribute('data-annotation-id')),
                domSelectedShapeIds: shapeElements
                    .filter((shape) => shape.classList.contains('is-selected'))
                    .map((shape) => shape.getAttribute('data-annotation-id')),
                shapeHitTestIds,
                visibleSelectionUi: Boolean(host?.querySelector('.pdf-annotation-selection-handles')),
                visiblePropertiesPopup: Boolean(document.querySelector('.annotation-properties')),
            };
        }),
        callWorkspaceCommand<IManagedShapeDebugShape[]>(page, 'getAllShapes'),
        callWorkspaceCommand<string[]>(page, 'getDeletedEmbeddedShapeAnnotationIds'),
        callWorkspaceCommand<string[]>(page, 'getDeletedEmbeddedShapeStableKeys'),
        readWorkspaceStateValues<{
            hasShapes?: boolean;
            hiddenEmbeddedAnnotationIds?: string[];
            selectedShapeId?: string | null;
        }>(page, ['hasShapes', 'hiddenEmbeddedAnnotationIds', 'selectedShapeId'], {
            requiredMethods: ['getAllShapes'],
            requiredProperties: [],
        }),
    ]);
    const shapes = shapeResult.value ?? [];
    const domSelectedShapeId = domState.domSelectedShapeIds[0] ?? null;
    return {
        ...domState,
        hasPdfViewer: shapeResult.called,
        // The public workspace snapshot can lag the annotation surface by a
        // render tick. Use the canonical command and painted DOM for the
        // assertions, while retaining the stale snapshot values as evidence.
        hasShapes: shapes.length > 0,
        selectedShapeId: domSelectedShapeId,
        exposedHasShapes: Boolean(viewerState.hasShapes),
        exposedSelectedShapeId: viewerState.selectedShapeId ?? null,
        shapes: shapes.map((shape) => ({
            id: shape.id,
            pageIndex: shape.pageIndex ?? null,
            type: shape.type ?? null,
            x: shape.x ?? null,
            y: shape.y ?? null,
            width: shape.width ?? null,
            height: shape.height ?? null,
            strokeWidth: shape.strokeWidth ?? null,
            source: shape.source ?? null,
            annotationId: shape.annotationId ?? null,
            stableKey: shape.stableKey ?? null,
            points: shape.points?.slice(0, 6) ?? null,
            strokes: shape.strokes?.slice(0, 2).map((points) => points.slice(0, 6)) ?? null,
        })),
        deletedAnnotationIds: deletedAnnotationIds.value ?? [],
        deletedStableKeys: deletedStableKeys.value ?? [],
        hiddenIds: viewerState.hiddenEmbeddedAnnotationIds ?? [],
    };
}

async function getPointInteractionDebugState(
    page: Page,
    point: {
        x: number;
        y: number;
    },
    pageNumber = 1,
) {
    return evaluateInPage(
        page,
        ({ ratioX, ratioY, targetPageNumber }: { ratioX: number; ratioY: number; targetPageNumber: number }) => {
            const isVisibleHost = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 100 && rect.height > 100;
            };
            const visibleHosts = Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).filter(isVisibleHost);
            const activeHost = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const host = activeHost && visibleHosts.includes(activeHost) ? activeHost : visibleHosts.length === 1 ? visibleHosts[0] : null;
            const pageContainer = host?.querySelector<HTMLElement>(`.page_container[data-page="${targetPageNumber}"]`) ?? null;
            const overlay = pageContainer?.querySelector<SVGElement>('.pdf-annotation-editor-layer') ?? null;
            if (!pageContainer || !overlay) {
                return null;
            }

            const overlayRect = overlay.getBoundingClientRect();
            const clientX = overlayRect.left + overlayRect.width * ratioX;
            const clientY = overlayRect.top + overlayRect.height * ratioY;
            const elementStack = document
                .elementsFromPoint(clientX, clientY)
                .slice(0, 12)
                .map((element) => ({
                    tag: element.tagName,
                    className:
                        element instanceof HTMLElement || element instanceof SVGElement
                            ? (element.className.baseVal ?? element.className ?? '')
                            : '',
                    dataAnnotationId: element instanceof HTMLElement ? (element.dataset.annotationId ?? null) : null,
                }));

            const overlayShapes = Array.from(overlay.querySelectorAll('g')).map((group, index) => ({
                index,
                className: group.getAttribute('class') ?? '',
                bbox: (() => {
                    try {
                        const box = group.getBBox();
                        return {
                            x: box.x,
                            y: box.y,
                            width: box.width,
                            height: box.height,
                        };
                    } catch {
                        return null;
                    }
                })(),
            }));

            return {
                clientX,
                clientY,
                elementStack,
                overlayShapes,
            };
        },
        {
            ratioX: point.x,
            ratioY: point.y,
            targetPageNumber: pageNumber,
        },
    );
}

async function waitForAllShapesEmbedded(page: Page, expectedCount: number) {
    const startedAt = Date.now();
    let shapes: IManagedShapeDebugShape[] = [];
    while (Date.now() - startedAt < 20_000) {
        shapes = (await callWorkspaceCommand<IManagedShapeDebugShape[]>(page, 'getAllShapes')).value ?? [];
        if (
            shapes.length === expectedCount &&
            shapes.every((shape) => shape.source === 'embedded' && typeof shape.annotationId === 'string' && shape.annotationId.length > 0)
        ) {
            return;
        }
        await delay(150);
    }
    throw new Error(`Timed out waiting for ${expectedCount} embedded shapes: ${JSON.stringify(shapes)}`);
}

interface IDrawShapePoint {
    x: number;
    y: number;
}

type TScenarioShapeKind = 'ink' | 'line';
type TScenarioSaveVia = 'handle' | 'toolbar';
type TScenarioDeleteVia = 'keyboard' | 'popup';
type TScenarioSaveSettle = 'shape-count' | 'embedded';
type TScenarioShapeSource = 'local' | 'embedded';

interface IInkScenarioShape {
    kind: 'ink';
    color: string;
    hit: IDrawShapePoint;
    points: readonly IDrawShapePoint[];
    drawMode?: 'mouse' | 'pointer';
}

interface ILineScenarioShape {
    kind: 'line';
    color: string;
    start: IDrawShapePoint;
    end: IDrawShapePoint;
    hit: IDrawShapePoint;
}

type TScenarioShape = IInkScenarioShape | ILineScenarioShape;

interface IDrawScenarioStep {
    action: 'draw';
    shapeIndexes: readonly number[];
    expectCount: number;
}

interface ISaveScenarioStep {
    action: 'save';
    via: TScenarioSaveVia;
    settle?: TScenarioSaveSettle;
    expectDiskCount?: number;
    expectToolbarClean?: boolean;
    expectNoCanvasInkForShapes?: readonly number[];
}

interface IDeleteScenarioStep {
    action: 'delete';
    shapeIndex: number;
    via?: TScenarioDeleteVia;
    expectCount: number;
    expectDeletedAnnotationIds?: number;
    expectSource?: TScenarioShapeSource;
    expectKind?: TScenarioShapeKind;
    expectDiskCount?: number;
}

interface IReopenScenarioStep {
    action: 'reopen';
    expectCount: number;
    expectNoCanvasInkForShapes?: readonly number[];
}

type TScenarioStep = IDrawScenarioStep | ISaveScenarioStep | IDeleteScenarioStep | IReopenScenarioStep;

interface ISavedShapeDeleteScenario {
    name: string;
    fixturePrefix: string;
    viewport?: {
        width: number;
        height: number;
    };
    shapes: readonly TScenarioShape[];
    steps: readonly TScenarioStep[];
}

const p = (x: number, y: number): IDrawShapePoint => ({
    x,
    y,
});

const ink = (
    color: string,
    hit: IDrawShapePoint,
    points: readonly IDrawShapePoint[],
    drawMode: IInkScenarioShape['drawMode'] = 'pointer',
): IInkScenarioShape => ({
    kind: 'ink',
    color,
    hit,
    points,
    drawMode,
});

const baseInkStrokes = [
    ink('#ef4444', p(0.24, 0.24), [p(0.18, 0.2), p(0.24, 0.24), p(0.31, 0.3)]),
    ink('#22c55e', p(0.56, 0.34), [p(0.46, 0.28), p(0.56, 0.34), p(0.66, 0.42)]),
    ink('#3b82f6', p(0.34, 0.62), [p(0.22, 0.58), p(0.34, 0.62), p(0.46, 0.7)]),
] as const;

const savedShapeDeleteScenarios = [
    {
        name: 'allows deleting a saved stroke immediately after save without leaving a ghost layer',
        fixturePrefix: 'draw-shape-immediate-delete',
        shapes: baseInkStrokes,
        steps: [
            {
                action: 'draw',
                shapeIndexes: [0, 1, 2],
                expectCount: 3,
            },
            {
                action: 'save',
                via: 'handle',
                settle: 'shape-count',
            },
            {
                action: 'delete',
                shapeIndex: 0,
                expectCount: 2,
                expectDeletedAnnotationIds: 1,
            },
        ],
    },
    {
        name: 'allows deleting a preexisting saved stroke after reopening the file without leaving a ghost layer',
        fixturePrefix: 'draw-shape-reopen-delete',
        shapes: baseInkStrokes,
        steps: [
            {
                action: 'draw',
                shapeIndexes: [0, 1, 2],
                expectCount: 3,
            },
            {
                action: 'save',
                via: 'handle',
                settle: 'shape-count',
            },
            {
                action: 'reopen',
                expectCount: 3,
                expectNoCanvasInkForShapes: [0],
            },
            {
                action: 'delete',
                shapeIndex: 0,
                expectCount: 2,
                expectDeletedAnnotationIds: 1,
            },
        ],
    },
] satisfies readonly ISavedShapeDeleteScenario[];

function getScenarioGhostPoints(shape: TScenarioShape) {
    if (shape.kind === 'line') {
        return [shape.start, shape.hit, shape.end];
    }

    return shape.points;
}

function getScenarioAnnotationSubtype(scenario: ISavedShapeDeleteScenario) {
    const firstShape = scenario.shapes[0];
    if (!firstShape) {
        throw new Error(`Scenario has no shapes: ${scenario.name}`);
    }

    return firstShape.kind === 'line' ? 'Line' : 'Ink';
}

async function expectScenarioAnnotationCount(scenario: ISavedShapeDeleteScenario, fixturePath: string, expectedCount: number) {
    const subtype = getScenarioAnnotationSubtype(scenario);
    const summary = await waitForAnnotationSubtypeCountOnDisk(fixturePath, subtype, expectedCount);
    expect(summary.bySubtype[subtype] ?? 0).toBe(expectedCount);
}

async function expectNoCanvasInkForScenarioShapes(page: Page, scenario: ISavedShapeDeleteScenario, shapeIndexes: readonly number[]) {
    for (const shapeIndex of shapeIndexes) {
        const shape = scenario.shapes[shapeIndex];
        if (!shape) {
            throw new Error(`Scenario references missing shape ${shapeIndex}: ${scenario.name}`);
        }
        expect(await hasVisibleCanvasInkAtPointWithOverlayHidden(page, shape.hit)).toBe(false);
    }
}

async function expectToolbarClean(page: Page) {
    const toolbarState = await getToolbarSaveDebugState(page);
    expect(toolbarState.activeTabDirty).toBe(false);
    if (toolbarState.toolbarSnapshot) {
        expect(toolbarState.toolbarSnapshot).toMatchObject({ canSave: false });
    }
}

async function saveForScenario(page: Page, step: ISaveScenarioStep, shapeCount: number) {
    if (step.via === 'toolbar') {
        await saveViaToolbarButton(page);
    } else {
        await saveViaWindowHandle(page);
    }

    await waitForShapeCount(page, shapeCount);
    if (step.settle === 'embedded') {
        await waitForAllShapesEmbedded(page, shapeCount);
    }
    if (step.expectToolbarClean) {
        await expectToolbarClean(page);
    }
}

async function drawScenarioShape(page: Page, shape: TScenarioShape) {
    await clickAnnotationTool(page, shape.kind === 'line' ? 'Line' : 'Draw');
    await setAnnotationColor(page, shape.color);
    if (shape.kind === 'line') {
        await dragLineSegment(page, {
            start: shape.start,
            end: shape.end,
        });
        return;
    }

    await dragInkStrokeWithMouse(page, shape.points);
}

async function drawScenarioShapes(page: Page, scenario: ISavedShapeDeleteScenario, step: IDrawScenarioStep) {
    const firstShape = scenario.shapes[step.shapeIndexes[0] ?? -1];
    await clickAnnotationTool(page, firstShape?.kind === 'line' ? 'Line' : 'Draw');
    await waitForActiveColorIndicator(page);

    for (const shapeIndex of step.shapeIndexes) {
        const shape = scenario.shapes[shapeIndex];
        if (!shape) {
            throw new Error(`Scenario references missing shape ${shapeIndex}: ${scenario.name}`);
        }
        await drawScenarioShape(page, shape);
    }

    await waitForShapeCount(page, step.expectCount);
    await waitForNoShapeSelectionUi(page);
}

async function waitForShapeCountWithScenarioDiagnostics(
    page: Page,
    scenario: ISavedShapeDeleteScenario,
    shape: TScenarioShape,
    expectedCount: number,
    stateAfterClick: Awaited<ReturnType<typeof getManagedShapeDebugState>>,
) {
    try {
        await waitForShapeCount(page, expectedCount);
    } catch (error) {
        const [managedShapeState, toolbarState, canvasGhostVisible, pointInteractionState] = await Promise.all([
            getManagedShapeDebugState(page),
            getToolbarSaveDebugState(page),
            hasVisibleCanvasInkAtPointWithOverlayHidden(page, shape.hit),
            getPointInteractionDebugState(page, shape.hit),
        ]);
        throw new Error(
            [
                `${scenario.name}: ${error instanceof Error ? error.message : String(error)}`,
                `stateAfterClick=${JSON.stringify(stateAfterClick)}`,
                `managedShapeState=${JSON.stringify(managedShapeState)}`,
                `toolbarState=${JSON.stringify(toolbarState)}`,
                `canvasGhostVisible=${JSON.stringify(canvasGhostVisible)}`,
                `pointInteractionState=${JSON.stringify(pointInteractionState)}`,
            ].join('\n'),
        );
    }
}

async function deleteScenarioShape(page: Page, scenario: ISavedShapeDeleteScenario, fixturePath: string, step: IDeleteScenarioStep) {
    const shape = scenario.shapes[step.shapeIndex];
    if (!shape) {
        throw new Error(`Scenario references missing shape ${step.shapeIndex}: ${scenario.name}`);
    }

    await clickPagePoint(page, shape.hit, 1, step.via === 'popup' ? 'right' : 'left');
    await waitForShapeSelectionUi(page);
    const stateAfterClick = await getManagedShapeDebugState(page);
    if (step.via === 'popup') {
        await deleteSelectedShapeViaPropertiesPopup(page);
    } else {
        await deleteSelectedShape(page);
    }

    await waitForShapeCountWithScenarioDiagnostics(page, scenario, shape, step.expectCount, stateAfterClick);
    await waitForNoVisibleInkAtPoints(page, getScenarioGhostPoints(shape));

    const stateAfterDelete = await getManagedShapeDebugState(page);
    if (typeof step.expectDeletedAnnotationIds === 'number') {
        expect(stateAfterDelete.deletedAnnotationIds).toHaveLength(step.expectDeletedAnnotationIds);
    }
    if (step.expectSource) {
        expect(stateAfterDelete.shapes).toHaveLength(step.expectCount);
        expect(stateAfterDelete.shapes.every((candidate) => candidate.source === step.expectSource)).toBe(true);
    }
    if (step.expectKind) {
        expect(stateAfterDelete.shapes).toHaveLength(step.expectCount);
        expect(stateAfterDelete.shapes.every((candidate) => candidate.type === step.expectKind)).toBe(true);
    }
    if (typeof step.expectDiskCount === 'number') {
        await expectScenarioAnnotationCount(scenario, fixturePath, step.expectDiskCount);
    }
}

async function runSavedShapeDeleteScenario(page: Page, scenario: ISavedShapeDeleteScenario) {
    if (scenario.viewport) {
        await page.setViewport(scenario.viewport);
    }

    const fixturePath = await createBlankFixturePdf(`${scenario.fixturePrefix}-${Date.now()}.pdf`, 1);
    await openPdfInApp(page, fixturePath);
    await waitForPdfLoaded(page);

    let shapeCount = 0;
    for (const [stepIndex, step] of scenario.steps.entries()) {
        try {
            switch (step.action) {
                case 'draw':
                    await drawScenarioShapes(page, scenario, step);
                    shapeCount = step.expectCount;
                    break;
                case 'save':
                    await saveForScenario(page, step, shapeCount);
                    if (typeof step.expectDiskCount === 'number') {
                        await expectScenarioAnnotationCount(scenario, fixturePath, step.expectDiskCount);
                    }
                    if (step.expectNoCanvasInkForShapes) {
                        await expectNoCanvasInkForScenarioShapes(page, scenario, step.expectNoCanvasInkForShapes);
                    }
                    break;
                case 'delete':
                    await deleteScenarioShape(page, scenario, fixturePath, step);
                    shapeCount = step.expectCount;
                    break;
                case 'reopen':
                    await openPdfInApp(page, fixturePath);
                    await waitForPdfLoaded(page);
                    await waitForViewerInteractive(page);
                    shapeCount = step.expectCount;
                    await waitForShapeCount(page, shapeCount);
                    if (step.expectNoCanvasInkForShapes) {
                        await expectNoCanvasInkForScenarioShapes(page, scenario, step.expectNoCanvasInkForShapes);
                    }
                    break;
                default: {
                    const exhaustiveStep: never = step;
                    throw new Error(`Unsupported scenario step: ${JSON.stringify(exhaustiveStep)}`);
                }
            }
        } catch (error) {
            const detail = error instanceof Error ? error.message : String(error);
            const managedShapeState = await getManagedShapeDebugState(page);
            throw new Error(
                [
                    `${scenario.name}: step ${stepIndex + 1} (${step.action}) failed`,
                    `step=${JSON.stringify(step)}`,
                    `shapeCount=${shapeCount}`,
                    `detail=${detail}`,
                    `managedShapeState=${JSON.stringify(managedShapeState)}`,
                ].join('\n'),
            );
        }
    }
}

describe('Electron E2E - Draw Shape Lifecycle', () => {
    let rendererErrorTracker: IRendererErrorTracker | null = null;

    // Every draw-shape test owns a full session relaunch: it starts one under a
    // fresh name and stops it in afterEach so managed-shape state cannot leak
    // between save cycles. The fixture must not also reset a session this suite
    // has already stopped.
    const sessionFixture = createElectronE2ESessionFixture({
        restartBeforeEach: false,
        sessionName: () => `e2e-draw-shapes-${Date.now()}`,
    });

    const startDrawShapeSession = async (extraEnv?: Record<string, string>) => {
        const session = await sessionFixture.start({
            sessionName: () => `e2e-draw-shapes-${Date.now()}`,
            ...(extraEnv ? { extraEnv } : {}),
        });
        if (session?.page) {
            rendererErrorTracker = createRendererErrorTracker(session.page);
        }
        return session;
    };

    afterEach(async () => {
        try {
            expect(rendererErrorTracker?.errors ?? []).toEqual([]);
        } finally {
            rendererErrorTracker?.detach();
            rendererErrorTracker = null;
            await sessionFixture.stop();
        }
    });

    it('preserves foreign threads, closed arrows and skewed markup through a sibling edit and comment Save', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'a37-save-fidelity-'));
        const sourcePath = join(directory, 'source.pdf');
        const source = await createAnnotationFidelityFixtureBytes();
        writeFileSync(sourcePath, source);
        writeFileSync(join(directory, 'before.pdf'), source);
        const before = await readAnnotationFidelitySnapshot(source);
        writeFileSync(join(directory, 'before.json'), JSON.stringify(before, null, 2));
        const session = await startDrawShapeSession({ EVB_RECORD_SESSION: '1' });
        const { page } = session;
        await openPdfInApp(page, sourcePath);
        await waitForPdfLoaded(page);
        await waitForViewerInteractive(page);
        await clickAnnotationTool(page, 'Select');
        await waitForShapeCount(page, 1);
        await page.screenshot({ path: join(directory, 'opened.png') });
        const siblingSelector =
            '.editor-pane.is-active g[data-annotation-kind="shape"][data-annotation-id*="sibling"] [data-annotation-hit-target]';
        await clickAsUser(page, siblingSelector);
        await page.keyboard.press('ArrowRight');
        await page.keyboard.press('Escape');
        await clickFoundAsUser(
            page,
            () =>
                Array.from(document.querySelectorAll('.editor-pane.is-active .note-item'))
                    .find((row) => row.textContent?.includes('Skewed original comment'))
                    ?.querySelector('.note-item-content'),
            undefined,
            {
                description: 'the imported skewed markup comment',
                count: 2,
            },
        );
        const textarea = 'textarea.note-window__textarea';
        await page.waitForSelector(textarea, { visible: true });
        await clickAsUser(page, textarea);
        await selectAllFocusedAnnotationText(page);
        await page.keyboard.type('Edited skewed comment with real input');
        await page.waitForFunction(
            () =>
                document.querySelector<HTMLTextAreaElement>('textarea.note-window__textarea')?.value ===
                'Edited skewed comment with real input',
        );
        await page.keyboard.press('Tab');
        await clickAsUser(page, '.note-window .note-window__close');
        await page.waitForFunction(
            () =>
                document
                    .querySelector('.editor-pane.is-active .notes-list')
                    ?.textContent?.includes('Edited skewed comment with real input') === true,
        );
        await waitForWorkspaceToolbarIdle(page);
        await page.screenshot({ path: join(directory, 'edited.png') });
        await clickAsUser(page, '.save-split-primary');
        await waitForWorkspaceToolbarIdle(page);
        await expect
            .poll(
                async () =>
                    (await readAnnotationFidelitySnapshot(readFileSync(sourcePath))).find((row) => row.name === 'skewed-markup')?.contents,
            )
            .toBe('Edited skewed comment with real input');
        const after = await readAnnotationFidelitySnapshot(readFileSync(sourcePath));
        writeFileSync(join(directory, 'after.json'), JSON.stringify(after, null, 2));
        // Collect every preservation failure from the same saved bytes.
        expect.soft(after).toHaveLength(before.length);
        for (const name of ['foreign-dashed', 'evb-shape:closed-arrow']) {
            expect
                .soft(
                    after.find((row) => row.name === name),
                    name,
                )
                .toEqual(before.find((row) => row.name === name));
        }
        for (const sourceThread of before.filter((row) => row.name === null)) {
            expect
                .soft(
                    after.find((row) => row.ref === sourceThread.ref),
                    'foreign Popup/reply',
                )
                .toEqual(sourceThread);
        }
        const markupBefore = before.find((row) => row.name === 'skewed-markup')!;
        const markupAfter = after.find((row) => row.name === 'skewed-markup')!;
        for (const key of ['quads', 'rect', 'appearance', 'appearanceStream', 'appearanceDictionary', 'resources'] as const) {
            expect.soft(markupAfter[key], key).toEqual(markupBefore[key]);
        }
        expect(after.find((row) => row.name === 'evb-shape:sibling')?.rect).not.toEqual(
            before.find((row) => row.name === 'evb-shape:sibling')?.rect,
        );
        await clickAsUser(page, '.editor-pane.is-active .tab.is-active .tab-close');
        await expect
            .poll(async () => (await readWorkspaceStateValues<{ originalPath?: string | null }>(page, ['originalPath'])).originalPath)
            .toBeNull();
        await openPdfInApp(page, sourcePath);
        await waitForPdfLoaded(page);
        await waitForShapeCount(page, 1);
        await page.waitForFunction(
            () =>
                document
                    .querySelector('.editor-pane.is-active .notes-list')
                    ?.textContent?.includes('Edited skewed comment with real input') === true,
        );
        await page.screenshot({ path: join(directory, 'reopened.png') });
        await runDesktopQpdfWasm({ command: 'check', inputPath: sourcePath }, { commandLabel: 'qpdf(e2e-draw-check)' });
        console.log(`A37 saved-byte evidence: ${directory}`);
    });

    it('keeps drawing undo and redo coherent after saving the new shape', async () => {
        const session = await startDrawShapeSession();
        const { page } = session;

        const fixturePath = await createBlankFixturePdf(`draw-shape-save-undo-redo-${Date.now()}.pdf`, 1);
        await openPdfInApp(page, fixturePath);
        await waitForPdfLoaded(page);

        await dragLineSegment(page, {
            start: {
                x: 0.18,
                y: 0.22,
            },
            end: {
                x: 0.66,
                y: 0.48,
            },
        });
        await waitForShapeCount(page, 1);
        await waitForShapeSidebarCount(page, 1);

        await saveViaWindowHandle(page);
        await waitForShapeCount(page, 1);
        await waitForShapeSidebarCount(page, 1);
        const annotationSummary = await waitForLineCountOnDisk(fixturePath, 1);
        expect(annotationSummary.bySubtype.Line ?? 0).toBe(1);

        await clickToolbarButtonWhenEnabled(page, 'Undo');
        await waitForShapeCount(page, 0);
        await waitForShapeSidebarCount(page, 0);

        await clickToolbarButtonWhenEnabled(page, 'Redo');
        await waitForShapeCount(page, 1);
        await waitForShapeSidebarCount(page, 1);
    });

    for (const scenario of savedShapeDeleteScenarios) {
        it(scenario.name, async () => {
            const session = await startDrawShapeSession();
            await runSavedShapeDeleteScenario(session.page, scenario);
        });
    }
});
