import { mkdtempSync, writeFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import type { TDocumentRef } from '@contracts/documentRef';
import { collectDocumentOpenDiagnostics } from '@tests/e2e/electron/helpers/collectDocumentOpenDiagnostics';
import { createMultiPageTextFixturePdf } from '@tests/e2e/electron/helpers/fixtures';
import { evaluateInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { startElectronE2ESession, type IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import { activateMenuItemAsUser } from '@tests/e2e/electron/helpers/userInput';
import {
    installCommittedSurfaceSampler,
    selectClaimedOpenTrace,
    stopCommittedSurfaceSampler,
    waitForCommittedSurfaceSamples,
} from '@tests/e2e/electron/helpers/viewerCommittedSurfaceContract';
import { triggerOpenPathInApp, waitForPdfLoaded } from '@tests/e2e/electron/helpers/viewerCore';

const OPEN_TIMEOUT_MS = 60_000;

describe('Electron E2E - File-open loader continuity (AP-17a)', () => {
    let session: IElectronE2ESession | null = null;
    const tempDirs: string[] = [];

    afterEach(async (context) => {
        if (context.task.result?.state === 'fail') {
            await session?.captureFailureArtifacts('file-open-loader-continuity');
        }
        await session?.stop();
        session = null;
        while (tempDirs.length > 0) {
            const dir = tempDirs.pop();
            if (dir) {
                await rm(dir, { recursive: true, force: true });
            }
        }
    });

    it('keeps a visible loading affordance from open trigger through first page paint without blank flashes', async () => {
        const fixturePath = await createMultiPageTextFixturePdf('file-open-loader-continuity.pdf', 3);
        const fixtureName = basename(fixturePath);
        session = await startElectronE2ESession(`e2e-file-open-loader-${Date.now()}`, { clean: true });
        const { page } = session;

        await page.waitForFunction(() => document.querySelector('#evb-startup-overlay') === null, { timeout: 30_000 });

        const deferred = await evaluateInPage(
            page,
            (targetPath: string) => Boolean(window.__deferDocumentOpenForAutomation?.(targetPath as TDocumentRef)),
            fixturePath,
        );
        expect(deferred).toBe(true);

        await installCommittedSurfaceSampler(page, { sampleCanvasPixels: true });
        try {
            await triggerOpenPathInApp(page, fixturePath, OPEN_TIMEOUT_MS);

            // Wait until the opening progress bar and centered indicator are
            // visibly presented while the open transaction is in flight.
            await expect
                .poll(
                    async () => {
                        const diag = await collectDocumentOpenDiagnostics(page);
                        if ('diagnosticError' in diag) {
                            return { ready: false, diag };
                        }
                        const { openAffordances } = diag;
                        return {
                            ready:
                                openAffordances.openingProgressVisible &&
                                openAffordances.openingIndicatorVisible &&
                                Boolean(openAffordances.openingIndicatorText?.includes(fixtureName)),
                            openAffordances,
                        };
                    },
                    { timeout: 15_000 },
                )
                .toMatchObject({ ready: true });

            const released = await evaluateInPage(
                page,
                (targetPath: string) => Boolean(window.__releaseDocumentOpenForAutomation?.(targetPath as TDocumentRef)),
                fixturePath,
            );
            expect(released).toBe(true);

            await waitForPdfLoaded(page, OPEN_TIMEOUT_MS);
            await waitForCommittedSurfaceSamples(page, {
                kind: 'committed-canvas',
                minimumSamples: 4,
                timeoutMs: 15_000,
            });
        } finally {
            await evaluateInPage(
                page,
                (targetPath: string) => window.__releaseDocumentOpenForAutomation?.(targetPath as TDocumentRef),
                fixturePath,
            ).catch(() => undefined);
        }

        const trace = await stopCommittedSurfaceSampler(page);
        const claimed = selectClaimedOpenTrace(trace);
        const finalDiag = await collectDocumentOpenDiagnostics(page);
        expect('diagnosticError' in finalDiag).toBe(false);
        if (!('diagnosticError' in finalDiag)) {
            expect(finalDiag.openAffordances.openingProgressVisible).toBe(false);
            expect(finalDiag.openAffordances.openingIndicatorVisible).toBe(false);
            expect(finalDiag.openAffordances.committedCanvasVisible).toBe(true);
        }

        const firstCanvasIndex = claimed.frames.findIndex((frame) => frame.kind === 'committed-canvas' && frame.canvasNonblank);
        expect(
            firstCanvasIndex,
            `expected a non-blank committed canvas frame; frames=${JSON.stringify(claimed.frames.map((f) => f.kind))}`,
        ).toBeGreaterThanOrEqual(0);
        const framesBeforeCanvas = claimed.frames.slice(0, firstCanvasIndex);
        expect(
            framesBeforeCanvas.some((frame) => frame.kind === 'opening-progress' || frame.kind === 'page-shell'),
            `expected an opening-progress or page-shell frame before first canvas; saw=${JSON.stringify(framesBeforeCanvas.map((f) => f.kind))}`,
        ).toBe(true);
        expect(
            claimed.frames.filter((frame) => frame.kind === 'blank'),
            `unexpected blank frames during open transition: ${JSON.stringify(claimed.frames.filter((f) => f.kind === 'blank'))}`,
        ).toEqual([]);
    });

    it('clears the opening loader and presents a visible error surface when opening a corrupt PDF fails', async () => {
        const scratchDir = mkdtempSync(join(tmpdir(), 'evb-corrupt-open-'));
        tempDirs.push(scratchDir);
        const corruptPath = join(scratchDir, 'corrupt-document.pdf');
        writeFileSync(corruptPath, Buffer.from('%PDF-1.7\nthis-is-corrupt-binary-data-without-xref\n%%EOF\n', 'utf8'));

        session = await startElectronE2ESession(`e2e-corrupt-file-open-${Date.now()}`, {
            clean: true,
            extraEnv: { EVB_E2E_OPEN_DIALOG_PATH: corruptPath },
        });
        const { page } = session;

        await page.waitForFunction(() => document.querySelector('#evb-startup-overlay') === null, { timeout: 30_000 });
        await activateMenuItemAsUser(page, { accelerator: 'CmdOrCtrl+O' });

        await expect
            .poll(
                async () => {
                    const diag = await collectDocumentOpenDiagnostics(page);
                    if ('diagnosticError' in diag) {
                        return { settledWithError: false, diag };
                    }
                    const { openAffordances } = diag;
                    return {
                        settledWithError:
                            openAffordances.visibleErrorSurfaces.length > 0 &&
                            !openAffordances.openingProgressVisible &&
                            !openAffordances.openingIndicatorVisible &&
                            !openAffordances.committedCanvasVisible &&
                            openAffordances.startVisible,
                        openAffordances,
                    };
                },
                { timeout: 25_000 },
            )
            .toMatchObject({ settledWithError: true });
    });
});
