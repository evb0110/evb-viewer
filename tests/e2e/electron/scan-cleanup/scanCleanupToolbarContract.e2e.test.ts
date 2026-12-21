import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PDFDocument } from 'pdf-lib';
import { afterAll, describe, expect, it } from 'vitest';
import type { Page } from 'puppeteer-core';
import { encodePng } from '@scripts/lib/raster-io-codec.mjs';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { activateWorkspaceTab } from '@tests/e2e/electron/helpers/workspaceTabs';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import { readPdfPageSnapshots } from '@tests/e2e/electron/helpers/fixtures';
import { waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { installCommittedSurfaceSampler, stopCommittedSurfaceSampler } from '@tests/e2e/electron/helpers/viewerCommittedSurfaceContract';
import {
    clickVisibleToolbarButton,
    openPdfInApp,
    setTabMemoryPolicyForE2E,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import { readWorkspaceStateValues, waitForWorkspaceToolbarIdle } from '@tests/e2e/electron/helpers/workspaceExpose';
import { SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR } from '@contracts/scan-cleanup/toolbarSelectors';

async function createLightweightTwoPageScanPdf(outputPath: string) {
    const pdf = await PDFDocument.create();
    pdf.setCreationDate(new Date('2026-01-01T00:00:00Z'));
    pdf.setModificationDate(new Date('2026-01-01T00:00:00Z'));
    // Two distinct lightweight scanned pages (portrait + slightly tinted verso)
    // keep cleanup deterministic and fast while exercising multi-page output.
    const specs = [
        { width: 420, height: 560, paper: 236, accent: [175, 42, 42] as const },
        { width: 420, height: 560, paper: 226, accent: [42, 130, 62] as const },
    ];
    for (const [pageIndex, spec] of specs.entries()) {
        const data = new Uint8Array(spec.width * spec.height * 3);
        const paperRow = new Uint8Array(spec.width * 3);
        const inkRow = new Uint8Array(spec.width * 3);
        const markerRow = new Uint8Array(spec.width * 3);
        for (let x = 0; x < spec.width; x += 1) {
            const shade = spec.paper + Math.floor((12 * x) / spec.width);
            const ink = x > 44 && x < 372 - pageIndex * 24 && x % 19 < 12;
            const marker = x > 50 + pageIndex * 40 && x < 140 + pageIndex * 40;
            for (let channel = 0; channel < 3; channel += 1) {
                paperRow[x * 3 + channel] = shade;
                inkRow[x * 3 + channel] = ink ? 26 + pageIndex * 10 : shade;
                markerRow[x * 3 + channel] = marker ? spec.accent[channel]! : shade;
            }
        }
        for (let y = 0; y < spec.height; y += 1) {
            const isInk = y > 90 && y < 480 && y % 26 < 6;
            const isMarker = y > 32 && y < 62;
            data.set(isInk ? inkRow : isMarker ? markerRow : paperRow, y * spec.width * 3);
        }
        const image = await pdf.embedPng(
            encodePng({
                width: spec.width,
                height: spec.height,
                data,
                channels: 3,
                depth: 8,
            }),
        );
        pdf.addPage([210, 280]).drawImage(image, {
            x: 0,
            y: 0,
            width: 210,
            height: 280,
        });
    }
    writeFileSync(outputPath, await pdf.save());
    return outputPath;
}

describe('scan cleanup completion Save As', () => {
    const saveDir = join(tmpdir(), `scan-cleanup-save-as-suite-${Date.now()}-${process.pid}`);
    const savedPath = join(saveDir, 'saved-from-toast.pdf');
    mkdirSync(saveDir, { recursive: true });
    const sessionFixture = createElectronE2ESessionFixture({
        sessionName: () => `e2e-scan-cleanup-save-as-${Date.now()}`,
        restartBeforeEach: false,
        extraEnv: { EVB_E2E_SAVE_DIALOG_PATH: savedPath },
    });

    afterAll(async () => {
        await sessionFixture.stop();
        await rm(saveDir, {
            recursive: true,
            force: true,
        });
    });

    const runCleanupToToast = async (sourcePath: string) => {
        rmSync(savedPath, { force: true });
        const session = await sessionFixture.resetForE2E();
        const { page } = session;
        await openPdfInApp(page, sourcePath, 90_000);
        await waitForPdfLoaded(page, 90_000);
        await waitForViewerInteractive(page, 90_000);
        await clickVisibleToolbarButton(page, 'Clean up scan…');
        await page.waitForSelector('.scan-cleanup-surface', {
            timeout: 10_000,
            visible: true,
        });
        await waitForFunctionInPage(
            page,
            (primaryActionSelector: string) => {
                const action = document.querySelector<HTMLButtonElement>(primaryActionSelector);
                return action?.disabled === false && (action.textContent ?? '').includes('Clean up');
            },
            { timeout: 120_000 },
            SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR,
        );
        await clickAsUser(page, SCAN_CLEANUP_TOOLBAR_PRIMARY_ACTION_SELECTOR);
        await waitForFunctionInPage(
            page,
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('[data-slot="title"]')).some(
                    (title) => (title.textContent ?? '').trim() === 'Scan cleanup complete',
                ),
            { timeout: 180_000 },
        );
        return session;
    };
    const clickToastSaveAs = (page: Page) =>
        clickFoundAsUser(
            page,
            () =>
                Array.from(document.querySelectorAll<HTMLButtonElement>('button'))
                    .filter((button) => button.textContent?.trim() === 'Save as…' && button.checkVisibility())
                    .at(-1),
            null,
            { description: 'toast Save As' },
        );

    it('refuses a reopened file at the completed output path', async () => {
        const sourcePath = await createLightweightTwoPageScanPdf(join(saveDir, `scan-cleanup-reopened-source-${Date.now()}.pdf`));
        const session = await runCleanupToToast(sourcePath);
        try {
            const outputPath = (await readWorkspaceStateValues(session.page, ['originalPath'])).originalPath;
            if (typeof outputPath !== 'string') {
                throw new Error('The cleaned output path is missing');
            }
            await clickAsUser(session.page, '.editor-pane.is-active .tab.is-active .tab-close');
            await clickFoundAsUser(
                session.page,
                () =>
                    Array.from(document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')).find(
                        (button) => button.textContent?.trim() === 'Discard changes',
                    ),
                null,
                { description: 'discard the completed output' },
            );
            await expect
                .poll(async () => (await readWorkspaceStateValues(session.page, ['originalPath'])).originalPath, { timeout: 10_000 })
                .not.toBe(outputPath);
            await openPdfInApp(session.page, outputPath, 30_000);
            await waitForPdfLoaded(session.page, 30_000);
            await clickToastSaveAs(session.page);
            await expect
                .poll(
                    async () => ({
                        warned: await session.page.evaluate(() =>
                            document.body.innerText.includes(
                                'Save As is no longer available from this notification. Use Save As in the cleaned PDF tab, or reopen the PDF.',
                            ),
                        ),
                        saved: existsSync(savedPath),
                    }),
                    { timeout: 10_000 },
                )
                .toEqual({
                    warned: true,
                    saved: false,
                });
        } finally {
            await rm(sourcePath, { force: true });
        }
    });

    it('saves the cleaned output, not the tab that is active when the toast is clicked', async () => {
        for (const leaveDuringSave of [false, true]) {
            const sourcePath = await createLightweightTwoPageScanPdf(
                join(saveDir, `scan-cleanup-save-as-source-${leaveDuringSave ? 'leave' : 'stay'}-${Date.now()}.pdf`),
            );
            const sourceSha = createHash('sha256').update(readFileSync(sourcePath)).digest('hex');
            let session: Awaited<ReturnType<typeof runCleanupToToast>> | undefined;
            const settlementErrors: string[] = [];
            const onConsole = (message: { text(): string }) => {
                if (/recovery settlement failed|Recovery protection is unavailable/u.test(message.text())) {
                    settlementErrors.push(message.text());
                }
            };
            try {
                session = await runCleanupToToast(sourcePath);
                await setTabMemoryPolicyForE2E(session.page, 'aggressive');
                const outputPath = (await readWorkspaceStateValues(session.page, ['originalPath'])).originalPath;
                if (typeof outputPath !== 'string' || !outputPath.endsWith('— cleaned.pdf')) {
                    throw new Error(`The cleanup output is not the active document: ${String(outputPath)}`);
                }
                // Observe uninterrupted Save As from the painted output. The
                // other variant retains the toast action from a different tab.
                if (leaveDuringSave) {
                    await activateWorkspaceTab(session, 0);
                } else {
                    await waitForPdfLoaded(session.page, 30_000);
                }
                session.page.on('console', onConsole);
                // The continuous oracle starts after the output paints; the
                // navigation variant also records its intentional tab changes.
                await installCommittedSurfaceSampler(session.page, { sampleCanvasPixels: true });
                await clickToastSaveAs(session.page);
                if (leaveDuringSave) {
                    await waitForFunctionInPage(
                        session.page,
                        () => document.querySelector('.tab.is-active')?.textContent?.includes('saved-from-toast.pdf') === true,
                        { timeout: 30_000 },
                    );
                    await activateWorkspaceTab(session, 0);
                    // Under the aggressive policy the inactive view unmounts. Wait
                    // until its document host also leaves after the save settles,
                    // so returning cannot hide a late settlement error by remounting.
                    await waitForFunctionInPage(
                        session.page,
                        () =>
                            document.querySelectorAll('.workspace-host').length === 1 &&
                            document.querySelectorAll('.document-session-host').length === 1,
                        { timeout: 30_000 },
                    );
                    await activateWorkspaceTab(session, 1);
                }
                await expect.poll(() => existsSync(savedPath), { timeout: 60_000 }).toBe(true);
                expect(createHash('sha256').update(readFileSync(savedPath)).digest('hex')).not.toBe(sourceSha);
                await waitForPdfLoaded(session.page, 30_000);
                await waitForViewerInteractive(session.page, 30_000);
                await waitForWorkspaceToolbarIdle(session.page);
                const trace = await stopCommittedSurfaceSampler(session.page);
                const blankFrames = trace.frames.filter((frame) => frame.kind === 'blank').map((frame) => frame.elapsedMs);
                const recoveryWarning = await session.page.evaluate(() =>
                    /PDF saved, but recovery could not be updated|Latest edits are not protected/u.test(document.body.innerText),
                );
                const painted = trace.frames.at(-1)?.canvasAuthorityReady === true && trace.frames.at(-1)?.canvasNonblank === true;
                console.log(
                    'Cleanup output Save As transition:',
                    JSON.stringify({ leaveDuringSave, settlementErrors, blankFrames, recoveryWarning, painted }),
                );
                expect.soft(settlementErrors, 'Saving a cleaned output must also settle its recovery state').toEqual([]);
                expect.soft(recoveryWarning, 'Save As must not leave a recovery warning').toBe(false);
                expect.soft(painted, 'The saved output must paint when selected again').toBe(true);
                expect(await readPdfPageSnapshots(savedPath), 'The published PDF must load with both output pages').toHaveLength(2);
                if (!leaveDuringSave) {
                    expect.soft(blankFrames, 'Save As must keep the cleaned page visible throughout publication').toEqual([]);
                }
            } finally {
                session?.page.off('console', onConsole);
                await rm(sourcePath, { force: true });
                rmSync(savedPath, { force: true });
            }
        }
    });
});
