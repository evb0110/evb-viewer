import { randomUUID } from 'node:crypto';
import { copyFileSync, existsSync, mkdirSync, statSync, writeFileSync } from 'node:fs';
import { basename, dirname, join } from 'node:path';
import { PDFDocument } from 'pdf-lib';
import { describe, expect, it } from 'vitest';
import { encodePng } from '@scripts/lib/raster-io-codec.mjs';
import { sessionDir } from '@scripts/electron-run/electronRunSessionPaths';
import { readWorkspaceRecoveryRecords } from '@scripts/electron-run/electronRunWorkspaceCheckpoint';
import { decodeWorkspaceCheckpoint } from '@contracts/workspaceCheckpoint';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { waitForRendererReady } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import {
    createFixturePath,
    createLargeScannedFixturePdf,
    createMultiPageTextFixturePdf,
    readPdfPageSnapshots,
} from '@tests/e2e/electron/helpers/fixtures';
import { evaluateInPage, waitForFunctionInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import {
    openPdfInApp,
    clickVisibleToolbarButton,
    goToPageViaToolbar,
    waitForPdfLoaded,
    waitForToolbarCurrentPage,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import { type IWorkspaceExposeProbeWindow, readWorkspaceStateValues } from '@tests/e2e/electron/helpers/workspaceExpose';

const sessionFixture = createElectronE2ESessionFixture({ sessionName: () => `e2e-scan-cleanup-required-page-ops-${Date.now()}` });

async function openCleanup(session: ReturnType<typeof sessionFixture.getSession>) {
    for (const toast of await session.page.$$('button[aria-label="Dismiss"]')) {
        if (await toast.isVisible()) {
            await clickAsUser(session.page, toast);
        }
    }
    await clickVisibleToolbarButton(session.page, 'Clean up scan…');
    await session.page.waitForSelector('.scan-cleanup-surface', {
        timeout: 20_000,
        visible: true,
    });
}

async function createLightweightOnePageScanPdf(filename: string) {
    const width = 420;
    const height = 560;
    const data = new Uint8Array(width * height * 3);
    const paperRow = new Uint8Array(width * 3);
    const inkRow = new Uint8Array(width * 3);
    const markerRow = new Uint8Array(width * 3);
    for (let x = 0; x < width; x += 1) {
        const shade = 232 + Math.floor((14 * x) / width);
        const ink = x > 48 && x < 372 && x % 19 < 12;
        const marker = x > 60 && x < 160;
        for (let channel = 0; channel < 3; channel += 1) {
            paperRow[x * 3 + channel] = shade;
            inkRow[x * 3 + channel] = ink ? 28 : shade;
            markerRow[x * 3 + channel] = marker ? (channel === 0 ? 185 : 45) : shade;
        }
    }
    for (let y = 0; y < height; y += 1) {
        const isInk = y > 96 && y < 470 && y % 26 < 6;
        const isMarker = y > 36 && y < 68;
        data.set(isInk ? inkRow : isMarker ? markerRow : paperRow, y * width * 3);
    }
    const pdf = await PDFDocument.create();
    pdf.setCreationDate(new Date('2026-01-01T00:00:00Z'));
    pdf.setModificationDate(new Date('2026-01-01T00:00:00Z'));
    const image = await pdf.embedPng(encodePng({ width, height, data, channels: 3, depth: 8 }));
    pdf.addPage([210, 280]).drawImage(image, { x: 0, y: 0, width: 210, height: 280 });
    const filePath = createFixturePath(filename);
    writeFileSync(filePath, await pdf.save());
    return filePath;
}

describe('scan cleanup required page ops', () => {
    it.each(['Black and white', 'Grayscale', 'Color'])(
        'completes a %s run with preserve quality and match size unchecked',
        async (mode) => {
            const session = sessionFixture.getSession();
            await session.command('windowResize', [1280, 900]);
            const fixturePath = await createLightweightOnePageScanPdf(
                `scan-cleanup-page-ops-${mode.toLowerCase().replaceAll(' ', '-')}.pdf`,
            );
            // The managed working copy is always document.pdf; the output must keep
            // the user's own file name instead.
            const sourceStem = `Сканы книги ${mode} 書`;
            const sourcePath = join(dirname(fixturePath), `${sourceStem}.pdf`);
            copyFileSync(fixturePath, sourcePath);
            await openPdfInApp(session.page, sourcePath, 90_000);
            await waitForPdfLoaded(session.page, 90_000);
            await waitForViewerInteractive(session.page, 90_000);
            await openCleanup(session);
            await waitForFunctionInPage(
                session.page,
                () =>
                    document.querySelector('.scan-cleanup-surface')?.getAttribute('data-detection-status') !== 'pending' &&
                    document.querySelector<HTMLButtonElement>('.scan-cleanup-toolbar-primary-action')?.disabled === false,
                { timeout: 120_000 },
            );
            await waitForFunctionInPage(
                session.page,
                () => {
                    const action = document.querySelector<HTMLButtonElement>('.scan-cleanup-toolbar-primary-action');
                    if (!action || action.disabled) {
                        return false;
                    }
                    const rect = action.getBoundingClientRect();
                    const hit = document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
                    return (
                        (hit === action || action.contains(hit)) &&
                        !/Building cleanup preview|Preview updating|Updating preview|Reading page images/i.test(document.body.innerText)
                    );
                },
                { timeout: 120_000 },
            );

            for (const label of [
                'The tools required for scan cleanup are unavailable on this system.',
                'Scan cleanup could not be completed',
            ]) {
                const toast = await session.page.$$('button');
                for (const button of toast) {
                    if ((await button.isVisible()) && (await button.evaluate((element, text) => element.innerText.includes(text), label))) {
                        await clickAsUser(session.page, button);
                    }
                }
            }

            await clickAsUser(session.page, '[data-document-output]');
            await clickFoundAsUser(
                session.page,
                (label: string) => [...document.querySelectorAll('[role="option"]')].find((el) => el.textContent?.trim() === label),
                mode,
                { description: mode },
            );

            for (const label of ['Match page sizes']) {
                const checked = await session.page.evaluate((text: string) => {
                    const fieldLabel = [...document.querySelectorAll('label')].find((node) => node.textContent?.trim() === text);
                    const checkbox = document.getElementById(fieldLabel?.htmlFor ?? '');
                    if (!checkbox) {
                        throw new Error(`${text} checkbox is missing`);
                    }
                    return checkbox.getAttribute('aria-checked') === 'true';
                }, label);
                if (checked) {
                    await clickFoundAsUser(
                        session.page,
                        (text: string) => [...document.querySelectorAll('label')].find((node) => node.textContent?.trim() === text),
                        label,
                        { description: label },
                    );
                }
            }

            const actionSelector = '.scan-cleanup-toolbar-primary-action';
            await waitForFunctionInPage(
                session.page,
                (selector: string) => {
                    const action = document.querySelector<HTMLButtonElement>(selector);
                    if (!action || action.disabled || action.getAttribute('aria-disabled') === 'true') {
                        return false;
                    }
                    const rect = action.getBoundingClientRect();
                    const hit = document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
                    const previewRunning = /Building cleanup preview|Preview updating|Updating preview|Reading page images/i.test(
                        document.body.innerText,
                    );
                    return (hit === action || action.contains(hit)) && !previewRunning;
                },
                { timeout: 120_000 },
                actionSelector,
            );
            const action = await session.page.$(actionSelector);
            const actionRect = await action!.boundingBox();
            expect(actionRect).toBeTruthy();
            const actionState = await action!.evaluate((element, rect) => {
                const x = rect.x + rect.width / 2;
                const y = rect.y + rect.height / 2;
                return {
                    disabled: element instanceof HTMLButtonElement && element.disabled,
                    ariaDisabled: element.getAttribute('aria-disabled'),
                    rect,
                    hit: document.elementFromPoint(x, y)?.outerHTML,
                    previewRunning: /Building cleanup preview|Preview updating|Updating preview|Reading page images/i.test(
                        document.body.innerText,
                    ),
                };
            }, actionRect!);
            console.log(`scan-cleanup-run-${mode}`, JSON.stringify(actionState));
            expect(actionState.disabled).toBe(false);
            expect(actionState.ariaDisabled).not.toBe('true');
            expect(actionState.previewRunning).toBe(false);
            await clickAsUser(session.page, action!);

            await waitForFunctionInPage(
                session.page,
                (source: string) => {
                    const active = (window as IWorkspaceExposeProbeWindow).__evbTestApi?.readActiveWorkspaceStateValues?.(['originalPath']);
                    return (
                        (typeof active?.originalPath === 'string' &&
                            active.originalPath !== source &&
                            active.originalPath.endsWith('— cleaned.pdf')) ||
                        /evb-pdf-page-ops|evb-engine|The document engine is missing|Scan cleanup could not be completed/iu.test(
                            document.body.innerText,
                        )
                    );
                },
                { timeout: 180_000 },
                sourcePath,
            );
            expect(await session.page.evaluate(() => document.body.innerText)).not.toMatch(
                /evb-pdf-page-ops|evb-engine|The document engine is missing|Scan cleanup could not be completed/iu,
            );
            const outputState = await readWorkspaceStateValues(session.page, ['originalPath']);
            const outputPath = typeof outputState.originalPath === 'string' ? outputState.originalPath : null;
            expect(outputPath).toBeTruthy();
            expect(basename(outputPath!)).toBe(`${sourceStem} — cleaned.pdf`);
            expect(existsSync(outputPath!)).toBe(true);
            expect(statSync(outputPath!).size).toBeGreaterThan(0);
            expect(await readPdfPageSnapshots(outputPath!)).toEqual([
                {
                    pageNumber: 1,
                    rotation: 0,
                    textSnippet: '',
                },
            ]);
        },
    );
});

describe('scan cleanup completed output recovery', () => {
    it('brings back a finished output that was never opened, behind the tab the reader is in, once the window reloads', async () => {
        const session = sessionFixture.getSession();
        const readerPath = await createMultiPageTextFixturePdf('scan-cleanup-reading-position.pdf', 6);
        await openPdfInApp(session.page, readerPath, 60_000);
        await waitForPdfLoaded(session.page, 60_000);
        const readZoom = () =>
            evaluateInPage(
                session.page,
                () => document.querySelector('#editor-global-toolbar-host .zoom-controls-display-value')?.textContent?.trim() ?? '',
            );
        const defaultZoom = await readZoom();
        await clickVisibleToolbarButton(session.page, 'Zoom In');
        await waitForFunctionInPage(
            session.page,
            (before: string) => {
                const zoom = document.querySelector('#editor-global-toolbar-host .zoom-controls-display-value')?.textContent?.trim();
                return Boolean(zoom) && zoom !== before;
            },
            { timeout: 60_000 },
            defaultZoom,
        );
        const readingZoom = await readZoom();
        await goToPageViaToolbar(session.page, 4);
        // Recover a saved reading position, rather than racing the initial
        // checkpoint write for a document that has only just been opened.
        await expect
            .poll(
                () =>
                    readWorkspaceRecoveryRecords(session.name).some((record) => {
                        const checkpoint = decodeWorkspaceCheckpoint(record.checkpoint);
                        const tab = checkpoint?.tabs.find((candidate) => candidate.tabId === checkpoint.activeTabId);
                        return tab?.fileName === basename(readerPath) && tab.currentPage === 4 && tab.zoomMode === 'custom';
                    }),
                { timeout: 60_000 },
            )
            .toBe(true);
        const outputRoot = join(sessionDir(session.name), 'electron-user-data', 'scan-cleanup', 'output');
        const outputPath = join(outputRoot, randomUUID(), 'recovered — cleaned.pdf');
        mkdirSync(dirname(outputPath), { recursive: true });
        copyFileSync(await createLargeScannedFixturePdf('scan-cleanup-recovered.pdf', 1, 0), outputPath);
        writeFileSync(
            join(outputRoot, '.evb-scan-cleanup-completed-outputs.json'),
            JSON.stringify([
                {
                    version: 1,
                    outputPdfPath: outputPath,
                    completedAtMs: Date.now(),
                },
            ]),
        );
        const readOutputTabs = () =>
            session.page.evaluate(() =>
                [...document.querySelectorAll<HTMLElement>('[role="tab"]')]
                    .filter((tab) => tab.textContent?.includes('recovered — cleaned.pdf'))
                    .map((tab) => tab.getAttribute('aria-selected') === 'true'),
            );

        await session.page.reload({ waitUntil: 'domcontentloaded' });
        await waitForRendererReady(session.page);
        // The output's tab comes back once; the tab the reader was in stays in front.
        await waitForFunctionInPage(
            session.page,
            () => [...document.querySelectorAll('[role="tab"]')].some((tab) => tab.textContent?.includes('recovered — cleaned.pdf')),
            { timeout: 60_000 },
        );
        expect(await readOutputTabs()).toEqual([false]);
        const readReaderTitle = () => session.page.$eval('[role="tab"][aria-selected="true"]', (tab) => tab.textContent?.trim());
        expect(await readReaderTitle()).toContain(basename(readerPath));

        // Reloading again, before the reader ever chose it, keeps that one
        // background tab: it was kept, and the output is not brought back twice.
        await session.page.reload({ waitUntil: 'domcontentloaded' });
        await waitForRendererReady(session.page);
        await waitForFunctionInPage(
            session.page,
            () => [...document.querySelectorAll('[role="tab"]')].some((tab) => tab.textContent?.includes('recovered — cleaned.pdf')),
            { timeout: 60_000 },
        );
        expect(await readOutputTabs()).toEqual([false]);
        expect(await readReaderTitle()).toContain(basename(readerPath));
        await waitForToolbarCurrentPage(session.page, 4);
        await waitForFunctionInPage(
            session.page,
            (zoom: string) => {
                const container = document.querySelector<HTMLElement>(
                    '.editor-pane.is-active .workspace-host[data-workspace-active="true"] #pdf-viewer .page_container[data-page="4"]',
                );
                const viewport = container?.closest('#pdf-viewer')?.getBoundingClientRect();
                const canvas = container?.querySelector('canvas')?.getBoundingClientRect();
                return Boolean(
                    viewport &&
                    canvas &&
                    canvas.width > 0 &&
                    canvas.height > 0 &&
                    canvas.bottom > viewport.top &&
                    canvas.top < viewport.bottom &&
                    container?.querySelector('.text-layer')?.textContent?.includes('Page 4 sample text for annotations') &&
                    document.querySelector('#editor-global-toolbar-host .zoom-controls-display-value')?.textContent?.trim() === zoom,
                );
            },
            { timeout: 60_000 },
            readingZoom,
        );

        // Choosing it then shows the output, painted.
        await clickFoundAsUser(
            session.page,
            () =>
                [...document.querySelectorAll<HTMLElement>('[role="tab"]')].find((tab) =>
                    tab.textContent?.includes('recovered — cleaned.pdf'),
                ),
            undefined,
            { description: 'recovered output tab' },
        );
        await waitForFunctionInPage(
            session.page,
            (path: string) =>
                (window as IWorkspaceExposeProbeWindow).__evbTestApi?.readActiveWorkspaceStateValues?.(['originalPath'])?.originalPath ===
                path,
            { timeout: 60_000 },
            outputPath,
        );
        await waitForPdfLoaded(session.page, 60_000);
        expect(await readOutputTabs()).toEqual([true]);
    });
});
