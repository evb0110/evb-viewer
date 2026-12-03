import {randomBytes} from 'node:crypto';
import {createServer} from 'node:net';
import {readFile, writeFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {describe, expect, it} from 'vitest';
import {createMultiPageTextFixturePdf} from '@tests/e2e/electron/helpers/fixtures';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {
    openDocumentSidebarTab,
    openPdfInApp,
    setupScrollToPage,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';

describe('Electron E2E - MCP document.capture_page_image', () => {
    const sessionFixture = createElectronE2ESessionFixture({
        sessionName: () => `e2e-mcp-capture-${Date.now()}`,
        timeoutMs: 60_000,
    });

    it('captures scrolled and zoomed PDF pages through MCP without target-changed errors', async () => {
        let session = sessionFixture.getSession();
        const settingsPath = resolve('.devkit/sessions', session.name, 'electron-user-data/settings.json');
        let settings: Record<string, unknown> = {};
        try {
            settings = JSON.parse(await readFile(settingsPath, 'utf8')) as Record<string, unknown>;
        } catch {
            settings = {};
        }
        await writeFile(
            settingsPath,
            JSON.stringify({
                ...settings,
                agentMcpEnabled: true,
            }),
        );

        const reservation = createServer();
        await new Promise<void>((resolveListen) => reservation.listen(0, '127.0.0.1', resolveListen));
        const address = reservation.address();
        if (!address || typeof address === 'string') {
            throw new Error('No task MCP port');
        }
        const port = address.port;
        await new Promise<void>((resolveClose, rejectClose) => reservation.close((error) => (error ? rejectClose(error) : resolveClose())));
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
                    id: `${name}-${Date.now()}`,
                    method: 'tools/call',
                    params: {
                        name,
                        arguments: args,
                    },
                }),
            });
            expect(response.ok).toBe(true);
            return (await response.json()).result as {
                isError?: boolean;
                content?: Array<{
                    type: string;
                    text?: string;
                    data?: string;
                    mimeType?: string;
                }>;
                structuredContent?: Record<string, unknown>;
            };
        };

        const fixturePath = await createMultiPageTextFixturePdf(`mcp-capture-scrolled-${Date.now()}.pdf`, 12);
        await openPdfInApp(page, fixturePath);
        await waitForPdfLoaded(page);
        await waitForViewerInteractive(page);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await setupScrollToPage(page, 6);

        const snapshot = await call('evb_workspace_snapshot', {});
        const activeTabId = snapshot.structuredContent?.activeTabId as string;
        expect(activeTabId).toBeTruthy();

        // Capture the already-settled scrolled page (exact #1901 scenario where scrollTop > 0).
        const settledCapture = await call('evb_run_action', {
            id: 'document.capture_page_image',
            tabId: activeTabId,
            input: {
                page: 6,
                region: 'top',
            },
        });
        expect(settledCapture.isError, JSON.stringify(settledCapture)).not.toBe(true);
        const settledImage = settledCapture.content?.find((item) => item.type === 'image');
        expect(settledImage?.mimeType).toBe('image/png');
        expect((settledImage?.data?.length ?? 0) > 100).toBe(true);
        expect(settledCapture.structuredContent?.pageNumber).toBe(6);

        // Navigate and capture a different scrolled page (top region).
        const topCapture = await call('evb_run_action', {
            id: 'document.capture_page_image',
            tabId: activeTabId,
            input: {
                page: 8,
                region: 'top',
            },
        });
        expect(topCapture.isError, JSON.stringify(topCapture)).not.toBe(true);
        const topImage = topCapture.content?.find((item) => item.type === 'image');
        expect(topImage?.mimeType).toBe('image/png');
        expect((topImage?.data?.length ?? 0) > 100).toBe(true);
        expect(topCapture.structuredContent?.pageNumber).toBe(8);

        // Capture the bottom region of another scrolled page so rect-center navigation brings it into view.
        const bottomCapture = await call('evb_run_action', {
            id: 'document.capture_page_image',
            tabId: activeTabId,
            input: {
                page: 10,
                region: 'bottom',
            },
        });
        expect(bottomCapture.isError, JSON.stringify(bottomCapture)).not.toBe(true);
        const bottomImage = bottomCapture.content?.find((item) => item.type === 'image');
        expect(bottomImage?.mimeType).toBe('image/png');
        expect((bottomImage?.data?.length ?? 0) > 100).toBe(true);
        expect(bottomCapture.structuredContent?.pageNumber).toBe(10);

        // Zoom in past 200% so the page exceeds both viewport axes, then capture full & right regions.
        for (let step = 0; step < 5; step += 1) {
            const zoomResult = await call('evb_run_action', {
                id: 'view.zoom_in',
                tabId: activeTabId,
            });
            expect(zoomResult.isError, JSON.stringify(zoomResult)).not.toBe(true);
        }
        await waitForViewerInteractive(page);

        const zoomedFull = await call('evb_run_action', {
            id: 'document.capture_page_image',
            tabId: activeTabId,
            input: {
                page: 9,
                region: 'full',
            },
        });
        expect(zoomedFull.isError, JSON.stringify(zoomedFull)).not.toBe(true);
        const zoomedFullImage = zoomedFull.content?.find((item) => item.type === 'image');
        expect(zoomedFullImage?.mimeType).toBe('image/png');
        expect((zoomedFullImage?.data?.length ?? 0) > 100).toBe(true);
        expect(zoomedFull.structuredContent?.requestedCrop).toEqual({
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        });

        const zoomedRight = await call('evb_run_action', {
            id: 'document.capture_page_image',
            tabId: activeTabId,
            input: {
                page: 9,
                region: 'right',
            },
        });
        expect(zoomedRight.isError, JSON.stringify(zoomedRight)).not.toBe(true);
        const zoomedRightImage = zoomedRight.content?.find((item) => item.type === 'image');
        expect(zoomedRightImage?.mimeType).toBe('image/png');
        expect((zoomedRightImage?.data?.length ?? 0) > 100).toBe(true);
        expect((zoomedRight.structuredContent?.crop as {x: number}).x).toBeGreaterThanOrEqual(0.45);

        // view.go_to_page settles before returning currentPage.
        const navResult = await call('evb_run_action', {
            id: 'view.go_to_page',
            tabId: activeTabId,
            input: {page: 4},
        });
        expect(navResult.isError, JSON.stringify(navResult)).not.toBe(true);
        expect(navResult.structuredContent?.currentPage).toBe(4);
    });
});
