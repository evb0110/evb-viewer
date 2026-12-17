import type { IE2EWindow } from '@tests/e2e/electron/helpers/e2EWindow';
import { randomBytes } from 'node:crypto';
import { createServer } from 'node:net';
import { readFile, writeFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { createMultiPageTextFixturePdf } from '@tests/e2e/electron/helpers/fixtures';
import { clickAsUser } from '@tests/e2e/electron/helpers/userInput';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import type { IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import { waitForWorkspaceToolbarSnapshot } from '@tests/e2e/electron/helpers/workspaceExpose';
import { waitForViewportQuiet } from '@tests/e2e/electron/helpers/viewportPageObservation';
import { observeRendererErrors, readRuntimeErrorReportDetails } from '@tests/e2e/electron/helpers/rendererErrorObservation';
import {
    goToPageViaToolbar,
    openPdfInApp,
    setupScrollToPage,
    setTabMemoryPolicyForE2E,
    waitForPdfLoaded,
} from '@tests/e2e/electron/helpers/viewerCore';
import { activateWorkspaceTab as activateTab, createNewWorkspaceTab as createNewTab } from '@tests/e2e/electron/helpers/workspaceTabs';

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
        { timeout: 30_000 },
        reading!.page,
    );
    await waitForViewportQuiet(session.page);
    return (await session.page.evaluate(readReadingPointFromPage))!;
}

describe('Electron E2E - Inactive PDF Tabs', () => {
    let firstFixturePath = '';
    let secondFixturePath = '';

    const sessionFixture = createElectronE2ESessionFixture({ sessionName: () => `e2e-inactive-pdf-tabs-${Date.now()}` });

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
                        const text = host?.querySelector<HTMLElement>('.text-layer')?.innerText ?? '';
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
                    { timeout: 15_000 },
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

    it('keeps the PDF reading point at Fit Width under aggressive tab policy', async () => {
        const session = sessionFixture.getSession();
        await setTabMemoryPolicyForE2E(session.page, 'aggressive');
        const pdfPath = await createMultiPageTextFixturePdf(`tab-reading-point-${Date.now()}.pdf`, 30);
        await openPdfInApp(session.page, pdfPath);
        await waitForPdfLoaded(session.page);
        const documentTabId = await session.page.$eval(
            '.tab-list .tab.is-active[data-tab-id]',
            (element) => (element as HTMLElement).dataset.tabId!,
        );
        await goToPageViaToolbar(session.page, 12);
        const pageTop = await readSettledReadingPoint(session);
        // The reader then scrolls into the page, so the place is not a page top.
        const viewportRect = await session.page.$eval(
            '.editor-pane.is-active .workspace-host[data-workspace-active="true"] [data-document-viewer-chassis-viewport]',
            (element) => element.getBoundingClientRect().toJSON() as DOMRect,
        );
        await session.page.mouse.move(viewportRect.x + viewportRect.width / 2, viewportRect.y + viewportRect.height / 2);
        await session.page.mouse.wheel({ deltaY: 230 });
        const before = await readSettledReadingPoint(session);
        expect(Math.round(before.scrollTop - pageTop.scrollTop)).toBe(230);
        const documentHost = await session.page.$(`.workspace-host[data-workspace-tab-id="${documentTabId}"]`);

        await createNewTab(session);
        await session.page.waitForFunction(
            (tabId: string) => document.querySelector(`.workspace-host[data-workspace-tab-id="${tabId}"]`) === null,
            { timeout: 10_000 },
            documentTabId,
        );
        expect(await documentHost!.evaluate((host) => host.isConnected)).toBe(false);
        await clickAsUser(session.page, `.tab-list .tab[data-tab-id="${documentTabId}"]`);
        await waitForWorkspaceToolbarSnapshot(session.page, { currentPage: 12 });
        const after = await readSettledReadingPoint(session);

        // T1 and R3: the tab shows the same document point where it was left.
        const detail = JSON.stringify({
            before,
            after,
        });
        expect(after.page, detail).toBe(before.page);
        expect(Math.abs(after.offsetPx - before.offsetPx), detail).toBeLessThanOrEqual(1);
        expect(Math.abs(after.offsetXPx - before.offsetXPx), detail).toBeLessThanOrEqual(1);
    });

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
        const { page } = session;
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
                    ...(id === 'view.go_to_page' ? { input: { page: 3 } } : {}),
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
        const snapshot = await call('evb_run_action', { id: 'workspace.snapshot' });
        const target = snapshot.structuredContent.tabs.find((tab: { tabId: string }) => tab.tabId === targetTabId);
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
            expect(preview).toMatchObject({ isError: true });
            expect(JSON.stringify(preview)).toContain('not available without activating it');
        }
        expect(await readVisible()).toEqual(before);
        expect(await readSettledReadingPoint(session)).toEqual(point);
        await setTabMemoryPolicyForE2E(page, 'aggressive');
        const cold = await call('evb_run_action', { id: 'workspace.snapshot' });
        expect(cold.structuredContent.tabs.find((tab: { tabId: string }) => tab.tabId === targetTabId).workspaceAttached).toBe(false);
        const refused = await call('evb_read_action', {
            id: 'page_labels.preview',
            tabId: targetTabId,
            input: { ranges: [] },
        });
        expect(refused).toMatchObject({ isError: true });
        expect(JSON.stringify(refused)).toContain('not available without activating it');
        expect(await readVisible()).toEqual(before);
        expect(await readSettledReadingPoint(session)).toEqual(point);
        expect(await readFile(secondFixturePath)).toEqual(originalBytes);
        await session.command('screenshot', ['a40-passive-tabs']);
    });
});
