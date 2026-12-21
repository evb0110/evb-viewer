import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, join, resolve } from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import type { Page } from 'puppeteer-core';
import { decodeTiff } from '@scripts/lib/raster-io-codec.mjs';
import { requireDocumentRef } from '@contracts/documentRef';
import { createRequestId } from '@contracts/shared';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { writeDesktopEngineHoldHook } from '@tests/e2e/electron/helpers/pageOpsWorkerHook';
import { waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { readPdfAnnotationIndex } from '@tests/e2e/electron/helpers/readPdfAnnotationIndex';
import type { IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import { readToolbarPageIndicator } from '@tests/e2e/electron/helpers/toolbarPageIndicator';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import {
    openDjvuInApp,
    setTabMemoryPolicyForE2E,
    waitForActiveDocumentSource,
    waitForDjvuLoaded,
    waitForPdfLoaded,
} from '@tests/e2e/electron/helpers/viewerCore';
import { activateWorkspaceTab, createNewWorkspaceTab } from '@tests/e2e/electron/helpers/workspaceTabs';

// Lightweight 5-page DjVu held deterministically at its engine result boundary
// so the tab goes cold mid-conversion without burning time on an 80-page scan.
const sourcePath = resolve('tests/fixtures/djvu/sources/browser-tiff-5-pages.djvu');
const SOURCE_PAGE_COUNT = 5;
const sha256 = (path: string) => createHash('sha256').update(readFileSync(path)).digest('hex');
const sourceSha = sha256(sourcePath);

// The export replaces the chosen PDF inside the job's `djvu-export-` scratch,
// so the scratch leaving the app's state root marks the job's end.
function listExportScratch(tempRoot: string) {
    return readdirSync(tempRoot, {
        recursive: true,
        encoding: 'utf8',
    }).filter((entry) => basename(entry).startsWith('djvu-export-'));
}

function readActiveTabId(page: Page) {
    return page.$eval('.editor-pane.is-active .tab.is-active[data-tab-id]', (tab) => (tab as HTMLElement).dataset.tabId ?? '');
}

// Returns once native page work runs and the progress overlay is painted over the DjVu.
async function startConversion(session: IElectronE2ESession, tempRoot: string) {
    await openDjvuInApp(session.page, sourcePath, 120_000);
    await waitForDjvuLoaded(session.page, 120_000);
    expect((await readToolbarPageIndicator(session.page)).totalPagesText).toContain(String(SOURCE_PAGE_COUNT));
    await clickAsUser(session.page, '[data-focus-restore="djvu-convert"]');
    await clickFoundAsUser(
        session.page,
        () =>
            Array.from(
                Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"]'))
                    .find((element) => element.textContent?.includes('Convert DjVu to PDF'))
                    ?.querySelectorAll<HTMLButtonElement>('button') ?? [],
            ).find((candidate) => candidate.textContent?.trim() === 'Convert' && !candidate.disabled),
        null,
        {
            description: 'Convert in the DjVu conversion dialog',
            timeoutMs: 60_000,
        },
    );
    await expect.poll(() => listExportScratch(tempRoot), { timeout: 120_000 }).not.toEqual([]);
    await waitForFunctionInPage(
        session.page,
        () =>
            Array.from(document.querySelectorAll<HTMLElement>('.app-progress-overlay')).some((overlay) => {
                const rect = overlay.getBoundingClientRect();
                const hit = document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
                const percent = Number.parseInt(overlay.querySelector('.app-progress-overlay-percent')?.textContent ?? '', 10);
                return percent > 0 && percent < 98 && rect.height > 0 && hit !== null && overlay.contains(hit);
            }),
        { timeout: 30_000 },
    );
}

describe('DjVu conversion lifecycle', () => {
    // Each test's app gets its own temp and state root and save path.
    const suiteRoot = join(tmpdir(), `evb-e2e-djvu-lifecycle-${Date.now()}`);
    const switchRoot = join(suiteRoot, 'switch');
    const conversionEnv = (tempRoot: string) => ({
        TMPDIR: tempRoot,
        TMP: tempRoot,
        TEMP: tempRoot,
        EVB_APP_STATE_DIR: tempRoot,
        EVB_E2E_SAVE_DIALOG_PATH: join(tempRoot, 'converted.pdf'),
    });
    beforeAll(() => {
        mkdirSync(switchRoot, { recursive: true });
    });
    const sessions = createElectronE2ESessionFixture({
        sessionName: () => `e2e-djvu-lifecycle-switch-${Date.now()}`,
        restartBeforeEach: false,
        extraEnv: conversionEnv(switchRoot),
    });

    afterAll(async () => {
        await sessions.stop();
        rmSync(suiteRoot, {
            recursive: true,
            force: true,
        });
    });

    // Issue 979: a New Tab that makes the converting tab cold must not discard its conversion.
    it('saves the conversion of a tab made cold by New Tab and shows it when the tab returns', async () => {
        const armed = join(switchRoot, 'djvu-convert.armed');
        const held = join(switchRoot, 'djvu-convert.held');
        const released = join(switchRoot, 'djvu-convert.released');
        writeFileSync(armed, 'hold djvu-to-pdf result until converting tab goes cold');
        const holdEnv = writeDesktopEngineHoldHook(join(switchRoot, 'djvu-convert-hold.cjs'), {
            armedPath: armed,
            heldPath: held,
            releasedPath: released,
            operations: ['djvu-to-pdf'],
            consumeArmed: true,
            onlyOnSuccess: true,
        });
        // Its own app: an earlier test's session may run with the image combiner off.
        const session = await sessions.start({
            clean: true,
            sessionName: () => `e2e-djvu-lifecycle-switch-${Date.now()}`,
            extraEnv: {
                ...conversionEnv(switchRoot),
                ...holdEnv,
            },
        });
        const savePath = join(switchRoot, 'converted.pdf');
        try {
            // Warm cap 0: the inactive DjVu tab's viewer unmounts.
            await setTabMemoryPolicyForE2E(session.page, 'aggressive');
            await startConversion(session, switchRoot);
            const djvuTabId = await readActiveTabId(session.page);

            await createNewWorkspaceTab(session);
            const newTabId = await readActiveTabId(session.page);
            expect(newTabId).not.toBe(djvuTabId);
            await waitForFunctionInPage(
                session.page,
                (tabId: string) => document.querySelector(`.workspace-host[data-workspace-tab-id="${CSS.escape(tabId)}"]`) === null,
                { timeout: 30_000 },
                djvuTabId,
            );
            expect(listExportScratch(switchRoot), 'the conversion is still running when its tab goes cold').not.toEqual([]);
            writeFileSync(released, 'release djvu-to-pdf result after tab went cold');

            await expect
                .poll(() => listExportScratch(switchRoot), {
                    timeout: 120_000,
                    interval: 250,
                })
                .toEqual([]);
            expect(existsSync(savePath), 'the finished conversion left a PDF at the chosen path').toBe(true);
            const savedBytes = readFileSync(savePath);
            expect(savedBytes.subarray(0, 5).toString('latin1')).toBe('%PDF-');
            expect(savedBytes.subarray(-1024).toString('latin1')).toContain('%%EOF');
            expect((await readPdfAnnotationIndex(savePath)).pageCount).toBe(SOURCE_PAGE_COUNT);
            expect(sha256(sourcePath)).toBe(sourceSha);
            // The cold tab adopts the saved PDF, its title naming it, while the new tab stays selected.
            await waitForFunctionInPage(
                session.page,
                (args: { tabId: string; newTabId: string; fileName: string }) => {
                    const tab = document.querySelector<HTMLElement>(`.tab-list .tab[data-tab-id="${CSS.escape(args.tabId)}"]`);
                    const newTab = document.querySelector<HTMLElement>(`.tab-list .tab[data-tab-id="${CSS.escape(args.newTabId)}"]`);
                    return (
                        tab?.querySelector('.tab-label')?.textContent?.trim() === args.fileName &&
                        tab.getAttribute('aria-selected') !== 'true' &&
                        newTab?.getAttribute('aria-selected') === 'true'
                    );
                },
                { timeout: 30_000 },
                {
                    tabId: djvuTabId,
                    newTabId,
                    fileName: basename(savePath),
                },
            );
            // Finishing in the background does not take the reader away from the new tab.
            expect(await readActiveTabId(session.page)).toBe(newTabId);

            await activateWorkspaceTab(session, 0);
            expect(await readActiveTabId(session.page)).toBe(djvuTabId);
            await waitForActiveDocumentSource(session.page, savePath, 120_000);
            await waitForPdfLoaded(session.page, 120_000);
            expect((await readToolbarPageIndicator(session.page)).totalPagesText).toContain(String(SOURCE_PAGE_COUNT));
            expect(await session.page.$('.editor-pane.is-active .djvu-banner')).toBeNull();
        } finally {
            writeFileSync(released, 'ensure djvu-to-pdf hold releases on teardown');
        }
    });

    // The app's temp folder is tmpfs and the destination is on another device, as
    // with a tmpfs /tmp or a USB volume. The multi-page TIFF must still publish.
    it.skipIf(process.platform !== 'linux')('publishes a two-page DjVu as multi-page TIFF across devices', async () => {
        const fixture = resolve('tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu');
        const tempRoot = mkdtempSync(join('/dev/shm', 'evb-tiff-'));
        const destinationRoot = join(suiteRoot, 'cross-device-destination');
        const savePath = join(destinationRoot, 'pencil-export.tif');
        mkdirSync(destinationRoot, { recursive: true });
        try {
            expect(statSync(destinationRoot).dev, 'the destination must be on another device than the app temp folder').not.toBe(
                statSync(tempRoot).dev,
            );
            const session = await sessions.start({
                clean: true,
                sessionName: () => `e2e-djvu-tiff-cross-device-${Date.now()}`,
                extraEnv: {
                    ...conversionEnv(tempRoot),
                    EVB_E2E_SAVE_DIALOG_PATH: savePath,
                },
            });
            await openDjvuInApp(session.page, fixture, 120_000);
            await waitForDjvuLoaded(session.page, 120_000);
            const result = await session.page.evaluate(
                (path, requestId) => window.electronAPI!.imageExport.exportPdfToMultiPageTiff(path, undefined, requestId, 'djvu'),
                requireDocumentRef(fixture),
                createRequestId('djvu-tiff-cross-device'),
            );
            expect(result).toMatchObject({
                success: true,
                outputPaths: [savePath],
            });
            expect(decodeTiff(new Uint8Array(readFileSync(savePath)))).toHaveLength(2);
            expect(readdirSync(destinationRoot)).toEqual(['pencil-export.tif']);
        } finally {
            rmSync(tempRoot, {
                recursive: true,
                force: true,
            });
        }
    });
});
