import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { Page } from 'puppeteer-core';
import type { TDocumentRef } from '@contracts/documentRef';
import { expect, it } from 'vitest';
import { writePageOpsWorkerHook } from '@tests/e2e/electron/helpers/pageOpsWorkerHook';
import { startElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import { waitForPdfLoaded, waitForViewerInteractive } from '@tests/e2e/electron/helpers/viewerCore';
import { clickAsUser } from '@tests/e2e/electron/helpers/userInput';
import { readWorkspaceRecoveryRecords } from '@scripts/electron-run/electronRunWorkspaceCheckpoint';
import { stopSingleSession } from '@scripts/electron-run/stopSession';

import { electronAppTempDirPath } from '@scripts/electron-run/electronRunSessionPaths';

const SLOW_FILE_NAME = 'slow-opening.pdf';

function readTabTitles(page: Page) {
    return page.evaluate(() => Array.from(document.querySelectorAll('.tab'), (tab) => tab.textContent?.trim() ?? ''));
}

// Crashes the renderer, as running out of memory does, while the slow
// document is the shown tab, has not painted, and the recovery record names it.
async function crashWhileSlowDocumentOpens(page: Page, sessionName: string) {
    await expect
        .poll(
            async () => {
                const opening = await page
                    .evaluate(
                        (fileName: string) =>
                            (document.querySelector('.tab.is-active')?.textContent ?? '').includes(fileName) &&
                            document.querySelectorAll('.workspace-host[data-workspace-active="true"] .page_container--rendered').length ===
                                0,
                        SLOW_FILE_NAME,
                    )
                    .catch(() => false);
                return opening && JSON.stringify(readWorkspaceRecoveryRecords(sessionName)).includes(SLOW_FILE_NAME);
            },
            {
                timeout: 60_000,
                interval: 50,
            },
        )
        .toBe(true);
    const client = await page.createCDPSession();
    void client.send('Page.crash').catch(() => undefined);
}

it('does not reopen a document whose restore ended the renderer, says so, and keeps the workspace usable', async () => {
    const directory = mkdtempSync(join(tmpdir(), 'evb-renderer-crash-'));
    const goodPath = join(directory, 'good.pdf');
    const slowPath = join(directory, SLOW_FILE_NAME);
    copyFileSync(join(process.cwd(), 'tests/fixtures/release/packaged-core-smoke.pdf'), goodPath);
    copyFileSync(goodPath, slowPath);
    const sessionName = `e2e-renderer-crash-${Date.now()}`;
    const armed = join(directory, 'hold-restore-armed');
    const held = join(directory, 'hold-restore-held');
    const released = join(directory, 'hold-restore-released');
    // Hold restored PDF engine rendering replies at the desktop page-ops worker boundary
    // so the fixture becomes a slow open during recovery, independent of host speed.
    const extraEnv = writePageOpsWorkerHook(
        join(directory, 'hold-restore-render.cjs'),
        `
const emit = Worker.prototype.emit;
Worker.prototype.emit = function(event, ...args) {
    const [reply] = args;
    if (
        event !== 'message' ||
        (reply?.kind !== 'readViewerData' && reply?.kind !== 'readPageDisplayList' && reply?.kind !== 'decodePageImage') ||
        !fs.existsSync(${JSON.stringify(armed)})
    ) {
        return emit.call(this, event, ...args);
    }
    fs.writeFileSync(${JSON.stringify(held)}, String(reply.kind));
    waitForPath(this, ${JSON.stringify(released)}, true, () => emit.call(this, event, ...args));
    return true;
};
`,
    );
    let session = await startElectronE2ESession(sessionName, {
        clean: true,
        initialOpenPaths: [goodPath],
        extraEnv,
    });
    try {
        await waitForPdfLoaded(session.page, 60_000);
        await waitForViewerInteractive(session.page, 60_000);
        await session.page.evaluate(async (path: TDocumentRef) => {
            await window.__allowRendererFileOpenForAutomation?.(path);
            void window.__openFileDirect?.(path);
        }, slowPath as TDocumentRef);
        // Prepare a durable workspace before recovery. On low-tier hosts
        // its debounced checkpoint can arrive after the initial page paints.
        await session.page.waitForFunction(
            (fileName: string) =>
                (document.querySelector('.tab.is-active')?.textContent ?? '').includes(fileName) &&
                document.querySelectorAll('.workspace-host[data-workspace-active="true"] .page_container--rendered').length > 0,
            { timeout: 60_000 },
            SLOW_FILE_NAME,
        );
        await expect
            .poll(() => JSON.stringify(readWorkspaceRecoveryRecords(session.name)).includes(SLOW_FILE_NAME), { timeout: 60_000 })
            .toBe(true);
        const client = await session.page.createCDPSession();
        writeFileSync(armed, 'hold restored render');
        try {
            void client.send('Page.crash').catch(() => undefined);
            await expect.poll(() => existsSync(held), { timeout: 60_000 }).toBe(true);
            // Recovery really is opening this tab, without a painted page,
            // while its durable recovery record names the same document.
            await crashWhileSlowDocumentOpens(session.page, session.name);
        } finally {
            rmSync(armed, { force: true });
            writeFileSync(released, 'release restored render');
            await client.detach().catch(() => undefined);
        }

        // The next recovery keeps the workspace, leaves that document closed
        // and says so.
        await expect.poll(() => readTabTitles(session.page).catch(() => []), { timeout: 60_000 }).toEqual(['good.pdf', 'New Tab']);
        await expect
            .poll(
                () =>
                    session.page
                        .evaluate(() =>
                            Array.from(
                                document.querySelectorAll<HTMLElement>('[role="alert"], li[data-state]'),
                                (toast) => toast.innerText,
                            ).join('\n'),
                        )
                        .catch(() => ''),
                { timeout: 30_000 },
            )
            .toContain(`Document not reopened\n${SLOW_FILE_NAME} stopped the viewer while it was opening, so it was not reopened.`);
        const goodTab = await session.page.waitForSelector('::-p-xpath(//*[contains(@class, "tab") and normalize-space(.)="good.pdf"])', {
            visible: true,
        });
        await clickAsUser(session.page, goodTab!);
        await waitForPdfLoaded(session.page, 60_000);

        // A relaunch from the recovery record does not reopen it either. The
        // acknowledged restore removed its record; wait for the workspace's
        // own next checkpoint before ending the process.
        await expect
            .poll(
                () => {
                    const records = JSON.stringify(readWorkspaceRecoveryRecords(session.name));
                    return records.includes('good.pdf') && !records.includes(SLOW_FILE_NAME);
                },
                { timeout: 60_000 },
            )
            .toBe(true);
        await session.browser.disconnect();
        await stopSingleSession(session.name, {
            preserveWorkspaceCheckpoint: true,
            crashElectronBeforeStop: true,
        });
        session = await startElectronE2ESession(sessionName, { clean: false });
        await expect.poll(() => readTabTitles(session.page).catch(() => []), { timeout: 60_000 }).toEqual(['good.pdf', 'New Tab']);
    } finally {
        await session.stop();
        rmSync(directory, {
            recursive: true,
            force: true,
        });
    }
});

it('#1609 reports a corrupt orphan manifest through the existing recovery notice', async () => {
    const directory = mkdtempSync(join(tmpdir(), 'evb-corrupt-manifest-1609-'));
    const original = join(directory, 'recovery-input.pdf');
    copyFileSync(join(process.cwd(), 'tests/fixtures/release/packaged-core-smoke.pdf'), original);
    const originalBytes = readFileSync(original);
    const sessionName = `e2e-corrupt-manifest-1609-${Date.now()}`;
    let session = await startElectronE2ESession(sessionName, { clean: true, initialOpenPaths: [original] });
    try {
        await waitForPdfLoaded(session.page, 60_000);
        await waitForViewerInteractive(session.page, 60_000);
        const store = join(electronAppTempDirPath(session.name), 'document-store');
        const documents = join(store, 'documents');
        const [id] = readdirSync(documents);
        expect(id).toBeDefined();
        await session.browser.disconnect();
        await stopSingleSession(session.name, { preserveWorkspaceCheckpoint: true, crashElectronBeforeStop: true });
        // Model a crash before the window recorded a layout, with an existing but corrupt manifest.
        // Startup must retain this directory and report the recovery failure even without a named tab.
        rmSync(join(store, 'workspaces'), { recursive: true, force: true });
        // The runner preserves crash state only while a checkpoint exists. This empty checkpoint
        // names no document, so recovery still has to find the corrupt orphan itself.
        mkdirSync(join(store, 'workspaces'), { recursive: true });
        writeFileSync(join(store, 'workspaces', 'empty-window.json'), JSON.stringify({ version: 1, tabs: {}, layout: null }));
        const manifest = join(documents, id!, 'manifest.json');
        writeFileSync(manifest, '{corrupt recovery manifest');
        session = await startElectronE2ESession(sessionName, { clean: false });
        await expect
            .poll(
                () =>
                    session.page.evaluate(() =>
                        Array.from(
                            document.querySelectorAll<HTMLElement>('[role="alert"], li[data-state]'),
                            (toast) => toast.innerText,
                        ).join('\n'),
                    ),
                { timeout: 30_000 },
            )
            .toContain('Unsaved changes not found');
        expect(readFileSync(manifest, 'utf8')).toBe('{corrupt recovery manifest');
        expect(readFileSync(original)).toEqual(originalBytes);
        await session.page.screenshot({ path: join(process.env.TMPDIR ?? tmpdir(), 'recovery-notice.png') });
        expect(
            await session.page.evaluate(() =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="tab"]'), (tab) => tab.innerText).join('\n'),
            ),
        ).not.toContain('Recovered document.pdf');
    } finally {
        await session.stop();
        rmSync(directory, { recursive: true, force: true });
    }
});
