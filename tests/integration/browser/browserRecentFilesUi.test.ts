import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { PDFDocument } from 'pdf-lib';
import type { Download } from 'playwright';
import { describe, expect, it } from 'vitest';
import { LOCALE_MESSAGES } from '@i18n-app';
import { inspectLayout } from '@scripts/visual-review/inspect';
import { openBrowserViewer, seedBrowserViewer } from './browserViewer';
import { readDownloadBytes } from './browserIntegrationChromium';
import type { IBrowserLifecycleTestApi } from './documentLifecycleTestHelpers';
import {
    openPdfFromChooser,
    lifecycle,
    readPersistedDocumentBytes,
    collectConsoleProblems,
    addNote,
    noteTexts,
    readRecoveries,
    settleActiveOpen,
} from './documentLifecycleTestHelpers';

describe('browser document lifecycle UI', () => {
    it('fits the French recent-file prompt on a phone while keeping the full search label', async () => {
        const page = await lifecycle.browser.newPage({ isMobile: true, hasTouch: true, viewport: { width: 390, height: 844 } });
        try {
            await seedBrowserViewer(page, lifecycle.origin, { locale: 'fr', theme: 'light', uiScale: 'default' });
            await openBrowserViewer(page, lifecycle.origin);
            const name = LOCALE_MESSAGES.fr.emptyState.searchRecentFiles;
            const input = page.getByRole('searchbox', { name, exact: true });
            await input.waitFor();
            expect(await input.getAttribute('placeholder')).toBeTruthy();
            await page.evaluate(async () => {
                await document.fonts.ready;
            });
            expect(await page.evaluate(inspectLayout)).not.toContainEqual(expect.stringContaining(name));
        } finally {
            await page.close();
        }
    });

    it.each(['clean-open', 'clear-recent'])(
        'retains both notes in the download and stored copies through Save As and Save (%s)',
        async (mode) => {
            try {
                const context = await lifecycle.browser.newContext({
                    viewport: {
                        width: 1280,
                        height: 900,
                    },
                    acceptDownloads: true,
                });
                const page = await context.newPage();
                const problems = [collectConsoleProblems(page)];
                await openPdfFromChooser(page, {
                    name: 'review-saved.pdf',
                    mimeType: 'application/pdf',
                    buffer: readFileSync(resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf')),
                });
                await page.locator('.page_container--rendered canvas').first().waitFor({ timeout: 30000 });
                await addNote(page, 'review first saved note', {
                    x: 160,
                    y: 180,
                });
                await page.getByRole('button', { name: 'Open Note', exact: true }).click();
                expect(await page.getByRole('textbox', { name: 'Write annotation note', exact: true }).inputValue()).toBe(
                    'review first saved note',
                );
                await page.getByRole('button', { name: 'Minimize note', exact: true }).click();
                expect(await page.getByRole('button', { name: 'Save', exact: true }).isEnabled()).toBe(true);
                const recoveryCount = async () => (await readRecoveries(page)).length;
                await expect.poll(recoveryCount, { timeout: 30_000 }).toBe(1);
                const firstDownload = page.waitForEvent('download');
                await page
                    .getByRole('button', {
                        name: 'Save options',
                        exact: true,
                    })
                    .click();
                await page.getByRole('menuitem', { name: /^Save As/u }).click();
                const firstBytes = await readDownloadBytes(await firstDownload);
                expect(Array.from(noteTexts(await PDFDocument.load(firstBytes)))).toContain('review first saved note');
                await settleActiveOpen(page);
                await expect.poll(recoveryCount, { timeout: 30_000 }).toBe(0);
                if (mode === 'clear-recent') {
                    const sourceRef = await page.evaluate(() => {
                        const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                        return api.readActiveWorkspaceStateValues?.<{ originalPath: string }>(['originalPath']).originalPath;
                    });
                    const tabId = await page.locator('.tab.is-active[data-tab-id]').first().getAttribute('data-tab-id');
                    await page
                        .getByRole('button', {
                            name: 'New Tab',
                            exact: true,
                        })
                        .click();
                    await page
                        .getByRole('button', {
                            name: 'Clear Recent Files',
                            exact: true,
                        })
                        .click();
                    await page
                        .getByRole('button', {
                            name: 'Clear History',
                            exact: true,
                        })
                        .click();
                    await expect
                        .poll(() =>
                            page
                                .getByRole('button', {
                                    name: 'Remove from Recent',
                                    exact: true,
                                })
                                .count(),
                        )
                        .toBe(0);
                    expect(
                        await page.evaluate(async (ref) => {
                            const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                            const { size } = await api.getAutomationPlatformCapabilities!().documentFiles.statFile(ref);
                            return size > 0;
                        }, sourceRef!),
                    ).toBe(true);
                    expect((await readPersistedDocumentBytes(page, sourceRef!)).length).toBeGreaterThan(0);
                    await page.locator(`.tab[data-tab-id="${tabId}"]`).click();
                    await page.locator('.page_container--rendered canvas').first().waitFor({ timeout: 30000 });
                }
                await addNote(page, 'review second saved note', {
                    x: 260,
                    y: 280,
                });
                const downloads: Download[] = [];
                page.on('download', (download) => downloads.push(download));
                await page
                    .getByRole('button', {
                        name: 'Save',
                        exact: true,
                    })
                    .click();
                const workingRef = await page.evaluate(() => {
                    const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                    return api.readActiveWorkspaceStateValues?.<{ workingCopyPath: string }>(['workingCopyPath']).workingCopyPath;
                });
                const savedSource = await page.evaluate(() => {
                    const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                    return api.readActiveWorkspaceStateValues?.<{ originalPath: string }>(['originalPath']).originalPath;
                });
                await expect
                    .poll(
                        async () =>
                            Array.from(
                                noteTexts(await PDFDocument.load(Uint8Array.from(await readPersistedDocumentBytes(page, savedSource!)))),
                            ),
                        { timeout: 15_000 },
                    )
                    .toEqual(expect.arrayContaining(['review first saved note', 'review second saved note']));
                await expect.poll(() => downloads.length, { timeout: 15_000 }).toBe(1);
                const downloadedBytes = await readDownloadBytes(downloads[0]!);
                expect(Array.from(noteTexts(await PDFDocument.load(downloadedBytes)))).toEqual(
                    expect.arrayContaining(['review first saved note', 'review second saved note']),
                );
                const savedBytes = await readPersistedDocumentBytes(page, workingRef!);
                const savedTexts = Array.from(noteTexts(await PDFDocument.load(Uint8Array.from(savedBytes))));
                expect(savedTexts).toEqual(expect.arrayContaining(['review first saved note', 'review second saved note']));
                expect(await page.locator('.app-toast-failure').count()).toBe(0);
                expect(problems.flat()).toEqual([]);
            } finally {
                await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
            }
        },
        240_000,
    );
});
