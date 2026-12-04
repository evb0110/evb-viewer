import {createHash} from 'node:crypto';
import {
    chmodSync,
    copyFileSync,
    existsSync,
    mkdirSync,
    mkdtempSync,
    readdirSync,
    readFileSync,
    rmSync,
    statSync,
    writeFileSync,
} from 'node:fs';
import {tmpdir} from 'node:os';
import {basename, join, resolve} from 'node:path';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import type {Page} from 'puppeteer-core';
import {getDocument} from 'pdfjs-dist/legacy/build/pdf.mjs';
import * as UTIF from 'utif';
import {requireDocumentRef} from '@contracts/documentRef';
import {createRequestId} from '@contracts/shared';
import type {IDjvuOpenResult} from '@contracts/electronApiDjvu';
import {requirePageNumber} from '@contracts/pageNumbers';
import {setDjvuPageTextInFile} from '@tests/e2e/electron/helpers/djvuFixtureWriter';
import {getSessionInfo} from '@scripts/electron-run/electronRunSessionArtifacts';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {waitForFunctionInPage} from '@tests/e2e/electron/helpers/pageRuntime';
import {readPdfAnnotationIndex} from '@tests/e2e/electron/helpers/readPdfAnnotationIndex';
import type {IElectronE2ESession} from '@tests/e2e/electron/helpers/startElectronE2ESession';
import {readToolbarPageIndicator} from '@tests/e2e/electron/helpers/toolbarPageIndicator';
import {activateMenuItemAsUser, clickAsUser, clickFoundAsUser} from '@tests/e2e/electron/helpers/userInput';
import {
    openDjvuInApp,
    setTabMemoryPolicyForE2E,
    waitForActiveDocumentSource,
    waitForDjvuLoaded,
    waitForPdfLoaded,
} from '@tests/e2e/electron/helpers/viewerCore';
import {activateWorkspaceTab, createNewWorkspaceTab} from '@tests/e2e/electron/helpers/workspaceTabs';

// Thousands of blank pages keep the conversion running long enough to leave it midway.
const sourcePath = resolve('tests/fixtures/electron/djvu-fixtures/djvu-open-cancellation-5010-pages.djvu');
const SOURCE_PAGE_COUNT = 5010;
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
    // The compact manifest marks a conversion past setup, with native page work running.
    await expect
        .poll(() => listExportScratch(tempRoot).some((entry) => existsSync(join(tempRoot, entry, 'compact-manifest.jsonl'))), {
            timeout: 120_000,
        })
        .toBe(true);
    await waitForFunctionInPage(
        session.page,
        () =>
            Array.from(document.querySelectorAll<HTMLElement>('.app-progress-overlay')).some((overlay) => {
                const rect = overlay.getBoundingClientRect();
                const hit = document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
                return rect.height > 0 && hit !== null && overlay.contains(hit);
            }),
        {timeout: 30_000},
    );
}

describe('DjVu conversion lifecycle', () => {
    // Each test's app gets its own temp and state root and save path.
    const suiteRoot = join(tmpdir(), `evb-e2e-djvu-lifecycle-${Date.now()}`);
    const switchRoot = join(suiteRoot, 'switch');
    const closeRoot = join(suiteRoot, 'close');
    const conversionEnv = (tempRoot: string) => ({
        TMPDIR: tempRoot,
        TMP: tempRoot,
        TEMP: tempRoot,
        EVB_APP_STATE_DIR: tempRoot,
        EVB_E2E_SAVE_DIALOG_PATH: join(tempRoot, 'converted.pdf'),
        EVB_PDF_IMAGE_COMBINE_ENABLE: '1',
    });
    beforeAll(() => {
        mkdirSync(switchRoot, {recursive: true});
        mkdirSync(closeRoot, {recursive: true});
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

    it('refuses image export after the same DjVu is reopened and its tab closes', async () => {
        const fixture = resolve('tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu');
        const savePath = join(closeRoot, 'closed-source.png');
        const session = await sessions.start({
            clean: true,
            sessionName: () => `e2e-djvu-reopen-close-${Date.now()}`,
            extraEnv: {
                ...conversionEnv(closeRoot),
                EVB_E2E_OPEN_DIALOG_PATH: fixture,
                EVB_E2E_SAVE_DIALOG_PATH: savePath,
                EVB_PDF_IMAGE_COMBINE_ENABLE: '0',
            },
        });
        await activateMenuItemAsUser(session.page, {accelerator: 'CmdOrCtrl+O'});
        await waitForDjvuLoaded(session.page, 120_000);
        const tabId = await readActiveTabId(session.page);
        const accepted = session.page.evaluate(
            () =>
                new Promise<IDjvuOpenResult>((resolveOpen) => {
                    const stop = window.electronAPI!.djvu.onOpenComplete((result) => {
                        stop();
                        resolveOpen(result);
                    });
                }),
        );
        await activateMenuItemAsUser(session.page, {accelerator: 'CmdOrCtrl+O'});
        expect(await accepted).toMatchObject({success: true});
        // The reported same-path reopen can retain the opening skeleton, a
        // separate viewer defect. Observe readiness without requiring that
        // defect to be fixed before checking the accepted source's lifetime.
        await waitForDjvuLoaded(session.page, 10_000).catch(() => undefined);
        expect(await readActiveTabId(session.page)).toBe(tabId);
        expect(await session.page.$$eval('.tab-list .tab[data-tab-id]', (tabs) => tabs.length)).toBe(1);
        await activateMenuItemAsUser(session.page, {accelerator: 'CmdOrCtrl+W'});
        await waitForFunctionInPage(
            session.page,
            () =>
                document.body.innerText.includes('No file open') && !document.querySelector('[data-testid="document-page-source-viewer"]'),
            {timeout: 15_000},
        );
        // A boundary request after the real UI close must be refused, even
        // though an empty workspace no longer offers an Export menu action.
        const request = await session.page.evaluate(
            async (path, pageNumber) => {
                try {
                    await window.electronAPI!.imageExport.exportPdfToImages(path, [pageNumber], undefined, 'djvu');
                    return {refused: false};
                } catch (error) {
                    return {
                        refused: true,
                        error: String(error),
                    };
                }
            },
            requireDocumentRef(fixture),
            requirePageNumber(1),
        );
        expect(request).toMatchObject({refused: true});
        expect(existsSync(savePath), 'a closed source must leave no saved image').toBe(false);
    }, 180_000);

    // Issue 979: a New Tab that makes the converting tab cold must not discard its conversion.
    it('saves the conversion of a tab made cold by New Tab and shows it when the tab returns', async () => {
        // Its own app: an earlier test's session may run with the image combiner off.
        const session = await sessions.start({
            clean: true,
            sessionName: () => `e2e-djvu-lifecycle-switch-${Date.now()}`,
            extraEnv: conversionEnv(switchRoot),
        });
        const savePath = join(switchRoot, 'converted.pdf');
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
            {timeout: 30_000},
            djvuTabId,
        );

        await expect
            .poll(() => listExportScratch(switchRoot), {
                timeout: 420_000,
                interval: 1_000,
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
            (args: {tabId: string; newTabId: string; fileName: string}) => {
                const tab = document.querySelector<HTMLElement>(`.tab-list .tab[data-tab-id="${CSS.escape(args.tabId)}"]`);
                const newTab = document.querySelector<HTMLElement>(`.tab-list .tab[data-tab-id="${CSS.escape(args.newTabId)}"]`);
                return (
                    tab?.querySelector('.tab-label')?.textContent?.trim() === args.fileName &&
                    tab.getAttribute('aria-selected') !== 'true' &&
                    newTab?.getAttribute('aria-selected') === 'true'
                );
            },
            {timeout: 30_000},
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
    }, 600_000);

    // Issue 980: closing the last tab during a conversion ends the conversion with the document.
    it('ends the conversion when its last tab closes to an empty tab', async () => {
        const session = await sessions.start({
            clean: true,
            sessionName: () => `e2e-djvu-lifecycle-close-${Date.now()}`,
            extraEnv: conversionEnv(closeRoot),
        });
        await startConversion(session, closeRoot);
        const tabId = await readActiveTabId(session.page);

        await clickAsUser(session.page, '.editor-pane.is-active .tab.is-active .tab-close');
        // The last tab stays in place as an empty New Tab.
        await waitForFunctionInPage(
            session.page,
            (id: string) => {
                const tabs = Array.from(document.querySelectorAll<HTMLElement>('.tab-list .tab[data-tab-id]'));
                return (
                    tabs.length === 1 &&
                    tabs[0]!.dataset.tabId === id &&
                    tabs[0]!.getAttribute('aria-selected') === 'true' &&
                    tabs[0]!.textContent?.trim() === 'New Tab' &&
                    document.querySelector('[data-testid="document-page-source-page"], .djvu-banner') === null
                );
            },
            {timeout: 30_000},
            tabId,
        );

        // Once the close shows, the closed document's conversion is over.
        expect(listExportScratch(closeRoot), 'native export scratch when the closed tab shows New Tab').toEqual([]);
        expect(await session.page.$('.app-progress-overlay')).toBeNull();
        expect(existsSync(join(closeRoot, 'converted.pdf'))).toBe(false);
        expect(sha256(sourcePath)).toBe(sourceSha);
    }, 600_000);

    it('reports omitted source text on compact and direct success, leaving image-only exports quiet', async () => {
        const initialSession = sessions.getSession();
        writeFileSync(
            resolve('.devkit/sessions', initialSession.name, 'source-text-session.json'),
            JSON.stringify(getSessionInfo(initialSession.name)),
        );
        const notice =
            'Source text was not included. The converted PDF contains only page images. Run OCR to add searchable text for search and copy.';
        const directory = join(suiteRoot, 'text-notice');
        mkdirSync(directory, {recursive: true});
        const textSource = join(directory, 'text.djvu');
        const emptySource = join(directory, 'empty.djvu');
        const corpusSource = resolve('tests/fixtures/djvu/sources/mixed-dpi.djvu');
        copyFileSync(corpusSource, textSource);
        copyFileSync(corpusSource, emptySource);
        // Embed a real DjVu TXTa source text layer; the page images are the
        // tracked mixed-DPI corpus. Words, a coarse line and page-only text
        // all mean that either export strategy must report the omitted source text.
        setDjvuPageTextInFile(textSource, 1, {
            type: 'page',
            xmin: 0,
            ymin: 0,
            xmax: 640,
            ymax: 480,
            children: [
                {
                    type: 'line',
                    xmin: 50,
                    ymin: 350,
                    xmax: 570,
                    ymax: 400,
                    children: [
                        {
                            type: 'word',
                            xmin: 50,
                            ymin: 350,
                            xmax: 200,
                            ymax: 400,
                            text: 'Latin',
                        },
                        {
                            type: 'word',
                            xmin: 220,
                            ymin: 350,
                            xmax: 390,
                            ymax: 400,
                            text: 'Предисловие',
                        },
                        {
                            type: 'word',
                            xmin: 410,
                            ymin: 350,
                            xmax: 570,
                            ymax: 400,
                            text: 'ܐܪܡܝܐ',
                        },
                    ],
                },
                {
                    type: 'line',
                    xmin: 50,
                    ymin: 270,
                    xmax: 570,
                    ymax: 320,
                    text: 'Ελληνικά 漢字 📖',
                },
            ],
        });
        setDjvuPageTextInFile(textSource, 2, {
            type: 'page',
            xmin: 0,
            ymin: 0,
            xmax: 512,
            ymax: 512,
            text: 'Page-only source text',
        });
        const sourceHashes = [sha256(textSource), sha256(emptySource)];

        for (const [kind, strategy] of [
            ['text', 'compact'],
            ['empty', 'compact'],
            ['text', 'direct'],
            ['empty', 'direct'],
        ] as const) {
            const savePath = join(directory, `${kind}-${strategy}.pdf`);
            const session = await sessions.start({
                clean: true,
                sessionName: () => `e2e-djvu-text-notice-${kind}-${strategy}-${Date.now()}`,
                extraEnv: {
                    ...conversionEnv(directory),
                    EVB_E2E_SAVE_DIALOG_PATH: savePath,
                },
            });
            const artifactRoot = resolve('.devkit/sessions', session.name);
            writeFileSync(join(artifactRoot, 'source-text-session.json'), JSON.stringify(getSessionInfo(session.name)));
            await openDjvuInApp(session.page, kind === 'empty' ? emptySource : textSource, 120_000);
            await waitForDjvuLoaded(session.page, 120_000);
            await session.page.screenshot({path: join(artifactRoot, 'source-text-notice.png')});
            await clickAsUser(session.page, '[data-focus-restore="djvu-convert"]');
            if (strategy === 'direct') {
                await clickAsUser(session.page, '.convert-advanced-toggle');
                await waitForFunctionInPage(
                    session.page,
                    () => {
                        const radio = document.querySelector<HTMLButtonElement>('[role="radio"][value="direct-1"]');
                        return Boolean(radio && !radio.disabled);
                    },
                    {timeout: 30_000},
                );
                await clickAsUser(session.page, '[role="radio"][value="direct-1"]');
                await waitForFunctionInPage(
                    session.page,
                    () => document.querySelector('[role="radio"][value="direct-1"]')?.getAttribute('aria-checked') === 'true',
                    {timeout: 5_000},
                );
            }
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
                    description: 'Convert to PDF and read the result notice',
                    timeoutMs: 60_000,
                },
            );
            await waitForPdfLoaded(session.page, 120_000);
            const visibleNotices = await session.page.$$eval('[role="status"], [role="alert"]', (elements) =>
                elements.map((element) => (element as HTMLElement).innerText).join('\n'),
            );
            expect(visibleNotices.includes(notice)).toBe(kind === 'text');
            await session.page.screenshot({path: join(artifactRoot, 'result-text-notice.png')});
            copyFileSync(kind === 'empty' ? emptySource : textSource, join(artifactRoot, 'source.djvu'));
            copyFileSync(savePath, join(artifactRoot, 'saved.pdf'));
            const loadingTask = getDocument({data: new Uint8Array(readFileSync(savePath))});
            try {
                const savedPdf = await loadingTask.promise;
                expect(savedPdf.numPages).toBe(2);
                if (strategy === 'compact') {
                    expect((await (await savedPdf.getPage(1)).getTextContent()).items).toEqual([]);
                    expect((await (await savedPdf.getPage(2)).getTextContent()).items).toEqual([]);
                }
            } finally {
                await loadingTask.destroy();
            }
            expect([sha256(textSource), sha256(emptySource)]).toEqual(sourceHashes);
        }

        // Corrupt only the text chunk so DjVuText::decode fails with EOF while page
        // images remain readable. The optional notice probe must not refuse export.
        const sourceBytes = readFileSync(textSource);
        const textChunk = sourceBytes.indexOf('TXTa');
        expect(textChunk).toBeGreaterThan(0);
        const textLength = sourceBytes.readUInt32BE(textChunk + 4);
        expect(textChunk + 8 + textLength).toBeLessThanOrEqual(sourceBytes.length);
        sourceBytes.fill(0xff, textChunk + 8, textChunk + 8 + Math.min(textLength, 3));
        writeFileSync(textSource, sourceBytes);
        const boundedSourceSha = sha256(textSource);
        const savePath = join(directory, 'text-read-failure.pdf');
        const previousBytes = '%PDF-1.4\nprevious destination bytes\n';
        writeFileSync(savePath, previousBytes);
        const session = await sessions.start({
            clean: true,
            sessionName: () => `e2e-djvu-text-read-failure-${Date.now()}`,
            extraEnv: {
                ...conversionEnv(directory),
                EVB_E2E_SAVE_DIALOG_PATH: savePath,
            },
        });
        const artifactRoot = resolve('.devkit/sessions', session.name);
        writeFileSync(join(artifactRoot, 'source-text-session.json'), JSON.stringify(getSessionInfo(session.name)));
        await openDjvuInApp(session.page, textSource, 120_000);
        await waitForDjvuLoaded(session.page, 120_000);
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
                description: 'Convert a source with an unreadable text chunk',
                timeoutMs: 60_000,
            },
        );
        const readNotices = () =>
            session.page.$$eval('[role="status"], [role="alert"]', (elements) =>
                elements.map((element) => (element as HTMLElement).innerText).join('\n'),
            );
        await waitForPdfLoaded(session.page, 120_000);
        expect(await readNotices()).toContain(notice);
        const loadingTask = getDocument({data: new Uint8Array(readFileSync(savePath))});
        try {
            const savedPdf = await loadingTask.promise;
            expect(savedPdf.numPages).toBe(2);
            expect((await (await savedPdf.getPage(1)).getTextContent()).items).toEqual([]);
        } finally {
            await loadingTask.destroy();
        }
        expect(readFileSync(join(artifactRoot, 'session.log'), 'utf8')).toMatch(/Source text notice probe failed\b.*error=/u);
        expect(sha256(textSource)).toBe(boundedSourceSha);
        await session.page.screenshot({path: join(artifactRoot, 'source-text-read-failure.png')});
        copyFileSync(textSource, join(artifactRoot, 'source.djvu'));
        copyFileSync(savePath, join(artifactRoot, 'destination.pdf'));
    });

    // The app's temp folder is tmpfs and the destination is on another device, as
    // with a tmpfs /tmp or a USB volume. The multi-page TIFF must still publish.
    it.skipIf(process.platform !== 'linux')(
        'publishes a two-page DjVu as multi-page TIFF across devices',
        async () => {
            const fixture = resolve('tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu');
            const tempRoot = mkdtempSync(join('/dev/shm', 'evb-tiff-'));
            const destinationRoot = join(suiteRoot, 'cross-device-destination');
            const savePath = join(destinationRoot, 'pencil-export.tif');
            mkdirSync(destinationRoot, {recursive: true});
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
                        EVB_TIFF_COMBINE_NATIVE_ENABLE: '1',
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
                expect(UTIF.decode(new Uint8Array(readFileSync(savePath)))).toHaveLength(2);
                expect(readdirSync(destinationRoot)).toEqual(['pencil-export.tif']);
            } finally {
                rmSync(tempRoot, {
                    recursive: true,
                    force: true,
                });
            }
        },
        180_000,
    );

    // A read-only destination: the failure says why in the person's words,
    // never the hidden temporary file a raw filesystem message names.
    it.skipIf(process.platform !== 'linux' || process.getuid?.() === 0)(
        'explains an image export refused by a read-only folder without naming hidden files',
        async () => {
            const fixture = resolve('tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu');
            const destinationRoot = join(suiteRoot, 'read-only-destination');
            const savePath = join(destinationRoot, 'pencil.png');
            mkdirSync(destinationRoot, {recursive: true});
            const session = await sessions.start({
                clean: true,
                sessionName: () => `e2e-djvu-png-read-only-${Date.now()}`,
                extraEnv: {
                    ...conversionEnv(closeRoot),
                    EVB_E2E_SAVE_DIALOG_PATH: savePath,
                },
            });
            await openDjvuInApp(session.page, fixture, 120_000);
            await waitForDjvuLoaded(session.page, 120_000);
            chmodSync(destinationRoot, 0o555);
            try {
                const message = await session.page.evaluate(
                    async (path, requestId) => {
                        try {
                            await window.electronAPI!.imageExport.exportPdfToImages(path, undefined, requestId, 'djvu');
                            return 'exported';
                        } catch (error) {
                            return error instanceof Error ? error.message : String(error);
                        }
                    },
                    requireDocumentRef(fixture),
                    createRequestId('djvu-png-read-only'),
                );
                expect(message).toContain('EVB Viewer was not allowed to write in that folder.');
                expect(message).not.toMatch(/EACCES|copyfile|\.tmp\b/u);
            } finally {
                chmodSync(destinationRoot, 0o755);
            }
            expect(readdirSync(destinationRoot)).toEqual([]);
        },
    );
});
