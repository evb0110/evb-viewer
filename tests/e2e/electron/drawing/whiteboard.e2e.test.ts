import { basename } from 'node:path';
import type { Page } from 'puppeteer-core';
import { afterEach, describe, expect, it } from 'vitest';
import { PDFDocument } from 'pdf-lib';
import { readFile } from 'node:fs/promises';
import { createBlankFixturePdf, readPdfAnnotationSummary } from '@tests/e2e/electron/helpers/fixtures';
import { evaluateInPage, waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { activateMenuItemAsUser, clickAsUser } from '@tests/e2e/electron/helpers/userInput';
import { openAnnotationsTab, openPdfInApp, waitForPdfLoaded, waitForViewerInteractive } from '@tests/e2e/electron/helpers/viewerCore';

const ACTIVE_PANE = '.editor-pane.is-active';

function pageLayer(pageNumber: number) {
    return `${ACTIVE_PANE} .page_container[data-page="${pageNumber}"] .pdf-annotation-editor-layer`;
}

async function activeDocumentPath(page: Page) {
    return evaluateInPage(page, () => {
        const api = (
            window as Window & {
                __evbTestApi?: { readActiveWorkspaceStateValues?: (names: string[]) => Record<string, unknown> };
            }
        ).__evbTestApi;
        const path = api?.readActiveWorkspaceStateValues?.(['originalPath']).originalPath;
        return typeof path === 'string' ? path : null;
    });
}

async function activeTool(page: Page) {
    return evaluateInPage(page, () => {
        const api = (window as Window & { __evbTestApi?: { getActiveToolbarSnapshot?: () => { annotationTool?: string } | null } })
            .__evbTestApi;
        return api?.getActiveToolbarSnapshot?.()?.annotationTool ?? null;
    });
}

async function shapeCount(page: Page) {
    return evaluateInPage(
        page,
        (layer: string) => document.querySelectorAll(`${layer} g[data-annotation-kind="shape"][data-annotation-id]`).length,
        pageLayer(1),
    );
}

describe('Electron E2E - Whiteboard', () => {
    const sessionFixture = createElectronE2ESessionFixture({
        restartBeforeEach: false,
        sessionName: () => `e2e-whiteboard-${Date.now()}`,
    });

    afterEach(async () => {
        await sessionFixture.stop();
    });

    it('opens a whiteboard beside the document, draws, adds a page and keeps it on close without asking', async () => {
        const session = await sessionFixture.start({ sessionName: () => `e2e-whiteboard-${Date.now()}` });
        const { page } = session;
        const fixturePath = await createBlankFixturePdf(`whiteboard-source-${Date.now()}.pdf`, 1);
        await openPdfInApp(page, fixturePath);
        await waitForPdfLoaded(page);
        await waitForViewerInteractive(page);

        await activateMenuItemAsUser(page, { id: 'new-whiteboard' });
        await waitForFunctionInPage(page, () => document.querySelectorAll('[data-editor-pane-slot]').length === 2, { timeout: 15_000 });
        await waitForFunctionInPage(
            page,
            (layer: string) => {
                const element = document.querySelector<HTMLElement>(layer);
                const rect = element?.getBoundingClientRect();
                return element?.dataset.pdfAnnotationEditorReady === 'true' && rect !== undefined && rect.width > 0 && rect.height > 0;
            },
            { timeout: 20_000 },
            pageLayer(1),
        );
        // The new pane's document fits its width once it has loaded.
        await waitForPdfLoaded(page);
        await waitForViewerInteractive(page);
        const whiteboardPath = await activeDocumentPath(page);
        expect(whiteboardPath).not.toBeNull();
        expect(basename(whiteboardPath!)).toMatch(/^Whiteboard \d{4}-\d{2}-\d{2} \d{2}\.\d{2}(?: \(\d+\))?\.pdf$/u);
        // The whiteboard opens ready to draw.
        await waitForFunctionInPage(
            page,
            () =>
                (
                    window as Window & { __evbTestApi?: { getActiveToolbarSnapshot?: () => { annotationTool?: string } | null } }
                ).__evbTestApi?.getActiveToolbarSnapshot?.()?.annotationTool === 'draw',
            { timeout: 10_000 },
        );

        // Two mouse strokes: the draw tool stays on after the first.
        for (const y of [0.3, 0.5]) {
            const start = await evaluateInPage(
                page,
                ({ layer, ratio }: { layer: string; ratio: number }) => {
                    const rect = document.querySelector(layer)!.getBoundingClientRect();
                    return { x: rect.left + rect.width * 0.2, y: rect.top + rect.height * ratio, width: rect.width };
                },
                { layer: pageLayer(1), ratio: y },
            );
            await page.mouse.move(start.x, start.y);
            await page.mouse.down();
            await page.mouse.move(start.x + start.width * 0.5, start.y + 20, { steps: 10 });
            await page.mouse.up();
        }
        await waitForFunctionInPage(
            page,
            (layer: string) => document.querySelectorAll(`${layer} g[data-annotation-kind="shape"][data-annotation-id]`).length === 2,
            { timeout: 10_000 },
            pageLayer(1),
        );
        expect(await activeTool(page)).toBe('draw');

        await openAnnotationsTab(page);
        await clickAsUser(page, `${ACTIVE_PANE} [data-testid="annotation-whiteboard-add-page"]`);
        await waitForFunctionInPage(
            page,
            (pane: string) => document.querySelector(`${pane} .page_container[data-page="2"]`) !== null,
            {
                timeout: 20_000,
            },
            ACTIVE_PANE,
        );
        expect(await shapeCount(page)).toBe(2);

        // Closing the whiteboard saves it without the unsaved-changes question.
        await clickAsUser(page, `${ACTIVE_PANE} .tab-list .tab.is-active .tab-close:not(:disabled)`);
        await waitForFunctionInPage(
            page,
            (path: string) => {
                const api = (
                    window as Window & {
                        __evbTestApi?: { readActiveWorkspaceStateValues?: (names: string[]) => Record<string, unknown> };
                    }
                ).__evbTestApi;
                return api?.readActiveWorkspaceStateValues?.(['originalPath']).originalPath !== path;
            },
            { timeout: 20_000 },
            whiteboardPath!,
        );
        expect(await evaluateInPage(page, () => document.querySelectorAll('[role="alertdialog"], [role="dialog"]').length)).toBe(0);

        // Recent files lists the whiteboard, so it can be found again.
        const recentPaths = await evaluateInPage(page, async () => {
            const api = (
                window as Window & {
                    electronAPI?: { documentRecentFiles?: { recentFiles: { get: () => Promise<Array<{ originalPath: string }>> } } };
                }
            ).electronAPI;
            return ((await api?.documentRecentFiles?.recentFiles.get()) ?? []).map((file) => file.originalPath);
        });
        expect(recentPaths).toContain(whiteboardPath);

        const saved = await PDFDocument.load(await readFile(whiteboardPath!));
        expect(saved.getPageCount()).toBe(2);
        const summary = await readPdfAnnotationSummary(whiteboardPath!);
        expect(summary.bySubtype.Ink ?? 0).toBe(2);
    });
});
