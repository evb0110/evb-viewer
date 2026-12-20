import type { CDPSession, Page } from 'puppeteer-core';
import { afterEach, describe, expect, it } from 'vitest';
import { createBlankFixturePdf, readPdfAnnotationSummary } from '@tests/e2e/electron/helpers/fixtures';
import { evaluateInPage, waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { activateMenuItemAsUser } from '@tests/e2e/electron/helpers/userInput';
import { clickAnnotationTool } from '@tests/e2e/electron/helpers/viewerAnnotations';
import {
    clickToolbarButtonWhenEnabled,
    openAnnotationsTab,
    openPdfInApp,
    saveViaWindowHandle,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';

interface IPagePoint {
    x: number;
    y: number;
}

const ACTIVE_LAYER = '.editor-pane.is-active .page_container[data-page="1"] .pdf-annotation-editor-layer';

async function waitForShapeCount(page: Page, count: number) {
    await waitForFunctionInPage(
        page,
        ({ layer, expected }: { layer: string; expected: number }) =>
            document.querySelectorAll(`${layer} g[data-annotation-kind="shape"][data-annotation-id]`).length === expected,
        { timeout: 20_000 },
        { layer: ACTIVE_LAYER, expected: count },
    );
}

async function activeTool(page: Page) {
    return evaluateInPage(
        page,
        () => document.querySelector('.editor-pane.is-active .notes-panel .tool-button.is-active')?.getAttribute('data-tool') ?? null,
    );
}

/** Client coordinates of page-relative points on page 1 of the active pane. */
async function clientPoints(page: Page, points: readonly IPagePoint[]) {
    const resolved = await evaluateInPage(
        page,
        ({ layer, ratios }: { layer: string; ratios: Array<{ x: number; y: number }> }) => {
            const rect = document.querySelector<HTMLElement>(layer)?.getBoundingClientRect();
            return rect && rect.width > 0
                ? ratios.map((point) => ({ x: rect.left + rect.width * point.x, y: rect.top + rect.height * point.y }))
                : null;
        },
        { layer: ACTIVE_LAYER, ratios: points.map((point) => ({ x: point.x, y: point.y })) },
    );
    if (!resolved) {
        throw new Error('Page 1 annotation layer is not laid out');
    }
    return resolved;
}

/** Pen input through Chromium's input pipeline: real pen pointer events with pressure. */
async function penStroke(
    cdp: CDPSession,
    points: readonly IPagePoint[],
    button: 'left' | 'right' = 'left',
    beforeLift?: () => Promise<void>,
) {
    const buttons = button === 'left' ? 1 : 2;
    const [first, ...rest] = points;
    if (!first) {
        return;
    }
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: first.x, y: first.y, pointerType: 'pen', force: 0 });
    await cdp.send('Input.dispatchMouseEvent', {
        type: 'mousePressed',
        x: first.x,
        y: first.y,
        button,
        buttons,
        clickCount: 1,
        pointerType: 'pen',
        force: 0.6,
    });
    for (const point of rest) {
        await cdp.send('Input.dispatchMouseEvent', {
            type: 'mouseMoved',
            x: point.x,
            y: point.y,
            button,
            buttons,
            pointerType: 'pen',
            force: 0.6,
        });
    }
    await beforeLift?.();
    const last = rest.at(-1) ?? first;
    // A macOS tablet lift reports released buttons on a final move before the
    // release, and Chromium drops pointer capture before delivering pointerup.
    await cdp.send('Input.dispatchMouseEvent', {
        type: 'mouseMoved',
        x: last.x,
        y: last.y,
        button: 'none',
        buttons: 0,
        pointerType: 'pen',
        force: 0,
    });
    await cdp.send('Input.dispatchMouseEvent', {
        type: 'mouseReleased',
        x: last.x,
        y: last.y,
        button,
        buttons: 0,
        clickCount: 1,
        pointerType: 'pen',
        force: 0,
    });
}

function line(from: IPagePoint, to: IPagePoint, steps = 12): IPagePoint[] {
    return Array.from({ length: steps + 1 }, (_, index) => ({
        x: from.x + ((to.x - from.x) * index) / steps,
        y: from.y + ((to.y - from.y) * index) / steps,
    }));
}

async function visiblePaneSlotCount(page: Page) {
    return evaluateInPage(page, () => document.querySelectorAll('[data-editor-pane-slot]').length);
}

describe('Electron E2E - Pen tablet mode', () => {
    const sessionFixture = createElectronE2ESessionFixture({
        restartBeforeEach: false,
        sessionName: () => `e2e-pen-tablet-${Date.now()}`,
    });

    afterEach(async () => {
        await sessionFixture.stop();
    });

    it('draws with the pen over ink, moves with the mouse, erases with the side button and maximizes a pane', async () => {
        const session = await sessionFixture.start({ sessionName: () => `e2e-pen-tablet-${Date.now()}` });
        const { page } = session;
        const fixturePath = await createBlankFixturePdf(`pen-tablet-${Date.now()}.pdf`, 1);
        await openPdfInApp(page, fixturePath);
        await waitForPdfLoaded(page);
        await waitForViewerInteractive(page);

        await activateMenuItemAsUser(page, { id: 'pen-tablet-mode' });
        await openAnnotationsTab(page);
        await waitForFunctionInPage(
            page,
            () =>
                document
                    .querySelector('.editor-pane.is-active [data-testid="annotation-pen-tablet-mode"]')
                    ?.getAttribute('aria-checked') === 'true',
            { timeout: 10_000 },
        );
        await clickAnnotationTool(page, 'Draw');
        const cdp = await page.createCDPSession();
        try {
            // A horizontal pen stroke, showing the brush ring under the pen;
            // the tool stays armed afterwards.
            await penStroke(cdp, await clientPoints(page, line({ x: 0.2, y: 0.4 }, { x: 0.8, y: 0.4 })), 'left', async () => {
                await waitForFunctionInPage(
                    page,
                    (layer: string) => {
                        const ring = document.querySelector<HTMLElement>(`${layer} [data-pen-cursor]`);
                        return ring !== null && getComputedStyle(ring).display !== 'none' && ring.style.left !== '';
                    },
                    { timeout: 5_000 },
                    ACTIVE_LAYER,
                );
            });
            await waitForShapeCount(page, 1);
            expect(await activeTool(page)).toBe('draw');

            // A second stroke that starts on the first draws instead of moving it.
            await penStroke(cdp, await clientPoints(page, line({ x: 0.5, y: 0.4 }, { x: 0.5, y: 0.7 })));
            await waitForShapeCount(page, 2);
            expect(await activeTool(page)).toBe('draw');

            // The mouse drags the horizontal stroke down without drawing.
            const [grab, drop] = await clientPoints(page, [
                { x: 0.3, y: 0.4 },
                { x: 0.3, y: 0.3 },
            ]);
            await page.mouse.move(grab!.x, grab!.y);
            await page.mouse.down();
            await page.mouse.move(drop!.x, drop!.y, { steps: 8 });
            await page.mouse.up();
            await waitForShapeCount(page, 2);
            expect(await activeTool(page)).toBe('draw');

            // The side button erases the moved horizontal stroke and opens no menu.
            await penStroke(cdp, await clientPoints(page, line({ x: 0.3, y: 0.2 }, { x: 0.3, y: 0.38 })), 'right');
            await waitForShapeCount(page, 1);
            expect(await evaluateInPage(page, () => document.querySelectorAll('[role="menu"]').length)).toBe(0);
        } finally {
            await cdp.detach();
        }

        // The erase is one undo step.
        await clickToolbarButtonWhenEnabled(page, 'Undo');
        await waitForShapeCount(page, 2);
        await clickToolbarButtonWhenEnabled(page, 'Redo');
        await waitForShapeCount(page, 1);

        await saveViaWindowHandle(page);
        const summary = await readPdfAnnotationSummary(fixturePath);
        expect(summary.bySubtype.Ink ?? 0).toBe(1);

        await activateMenuItemAsUser(page, { id: 'new-pane-right' });
        await waitForFunctionInPage(page, () => document.querySelectorAll('[data-editor-pane-slot]').length === 2, { timeout: 10_000 });
        await activateMenuItemAsUser(page, { id: 'maximize-pane' });
        await waitForFunctionInPage(page, () => document.querySelectorAll('[data-editor-pane-slot]').length === 1, { timeout: 10_000 });
        expect(await evaluateInPage(page, () => document.querySelector('.editor-sash') === null)).toBe(true);
        await activateMenuItemAsUser(page, { id: 'maximize-pane' });
        await waitForFunctionInPage(page, () => document.querySelectorAll('[data-editor-pane-slot]').length === 2, { timeout: 10_000 });
        expect(await visiblePaneSlotCount(page)).toBe(2);
    });
});
