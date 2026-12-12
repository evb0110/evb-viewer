import type { Page } from 'puppeteer-core';
import type { IE2EWindow } from '@tests/e2e/electron/helpers/e2EWindow';
import { evaluateInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { getErrorMessage } from '@contracts/getErrorMessage';

export interface IDocumentOpenLoaderAffordanceSnapshot {
    committedCanvasVisible: boolean;
    openingIndicatorOpacity: number;
    openingIndicatorText: string | null;
    openingIndicatorVisible: boolean;
    openingProgressVisible: boolean;
    pageShellVisible: boolean;
    startVisible: boolean;
    visibleErrorSurfaces: Array<{
        description: string;
        role: string | null;
        title: string;
    }>;
}

export async function collectDocumentOpenDiagnostics(page: Page) {
    try {
        return await evaluateInPage(page, () => {
            const testWindow = window as IE2EWindow & {
                __evbTestApi?: {
                    collectWorkspaceDebugState?: () => unknown;
                    getAutomationEvents?: () => unknown[];
                };
            };
            const isElementVisible = (element: HTMLElement | null) => {
                if (!element?.isConnected) {
                    return false;
                }
                let current: HTMLElement | null = element;
                while (current) {
                    const style = window.getComputedStyle(current);
                    if (style.display === 'none' || style.visibility === 'hidden' || Number(style.opacity || '1') <= 0) {
                        return false;
                    }
                    current = current.parentElement;
                }
                const rect = element.getBoundingClientRect();
                return rect.width > 0 && rect.height > 0;
            };
            const activeHost =
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]') ??
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
            const openingProgress =
                activeHost?.querySelector<HTMLElement>('.workspace-host__opening-progress [role="progressbar"]') ?? null;
            const openingIndicator = activeHost?.querySelector<HTMLElement>('[data-testid="document-opening-indicator"]') ?? null;
            const openingIndicatorOpacity = openingIndicator ? Number(window.getComputedStyle(openingIndicator).opacity || '0') : 0;
            const pageShell = activeHost?.querySelector<HTMLElement>('.document-viewer-chassis__opening-page') ?? null;
            const startHost = activeHost?.querySelector<HTMLElement>('.workspace-host__start') ?? null;
            const renderedCanvas = Array.from(
                activeHost?.querySelectorAll<HTMLCanvasElement>(
                    '.page_container--rendered .page_canvas canvas, .page_container--rendered canvas',
                ) ?? [],
            ).find((canvas) => canvas.width > 0 && canvas.height > 0 && isElementVisible(canvas));
            const toastErrorPattern = /failed|error|unable|corrupt|invalid|cannot|could not|damaged|unsupported/iu;
            const visibleErrorSurfaces = Array.from(
                document.querySelectorAll<HTMLElement>('[role="alert"], [role="status"], li[data-slot="root"], [data-sonner-toast]'),
            )
                .filter((element) => isElementVisible(element) && !element.matches('[data-testid="document-opening-indicator"]'))
                .map((element) => {
                    const title = element.querySelector<HTMLElement>('[data-slot="title"]')?.textContent?.trim() ?? '';
                    const description =
                        element.querySelector<HTMLElement>('[data-slot="description"]')?.textContent?.trim() ??
                        element.textContent?.replace(/\s+/gu, ' ').trim() ??
                        '';
                    return {
                        description,
                        role: element.getAttribute('role'),
                        title,
                    };
                })
                .filter((surface) => {
                    const combined = `${surface.title} ${surface.description}`.trim();
                    return combined.length > 0 && (surface.role === 'alert' || toastErrorPattern.test(combined));
                });

            const openAffordances: IDocumentOpenLoaderAffordanceSnapshot = {
                committedCanvasVisible: Boolean(renderedCanvas),
                openingIndicatorOpacity,
                openingIndicatorText: openingIndicator?.textContent?.replace(/\s+/gu, ' ').trim() ?? null,
                openingIndicatorVisible: Boolean(openingIndicator && isElementVisible(openingIndicator) && openingIndicatorOpacity > 0.05),
                openingProgressVisible: isElementVisible(openingProgress),
                pageShellVisible: isElementVisible(pageShell),
                startVisible: isElementVisible(startHost),
                visibleErrorSurfaces,
            };

            return {
                automationEvents: testWindow.__evbTestApi?.getAutomationEvents?.().slice(-20) ?? [],
                bodyText: document.body?.innerText.slice(0, 2_000) ?? '',
                openAffordances,
                tabs: Array.from(document.querySelectorAll<HTMLElement>('[role="tab"], .tab'))
                    .slice(0, 20)
                    .map((tab) => ({
                        ariaSelected: tab.getAttribute('aria-selected'),
                        text: tab.textContent?.trim().slice(0, 200) ?? '',
                    })),
                url: window.location.href,
                workspace: testWindow.__evbTestApi?.collectWorkspaceDebugState?.() ?? null,
            };
        });
    } catch (error) {
        return { diagnosticError: getErrorMessage(error) };
    }
}
