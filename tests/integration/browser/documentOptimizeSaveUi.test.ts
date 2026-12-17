import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync, rmSync, mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { resolve } from 'node:path';
import { PDFDocument, PDFName } from 'pdf-lib';
import { runDesktopQpdfWasm, shutdownQpdfWasmWorkers } from '@electron/native-tools/qpdfWasmWorkerClient';
import type { BrowserContext } from 'playwright';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { installPageOpsQpdfTestLane } from '@tests/helpers/pageOpsQpdfTestLane';
import type { IBrowserLifecycleTestApi } from './documentLifecycleTestHelpers';
import { openPdfFromChooser, lifecycle, waitForOpenFileReady, addNote, noteTexts } from './documentLifecycleTestHelpers';

describe('browser document lifecycle UI', () => {
    let temporaryDirectory: string;
    let persistentContext: BrowserContext | undefined;
    let uninstallPageOpsQpdfLane: (() => void) | null = null;

    beforeAll(() => {
        uninstallPageOpsQpdfLane = installPageOpsQpdfTestLane();
    });

    afterAll(async () => {
        await shutdownQpdfWasmWorkers();
        uninstallPageOpsQpdfLane?.();
        uninstallPageOpsQpdfLane = null;
    });

    beforeEach(() => {
        temporaryDirectory = mkdtempSync(resolve(tmpdir(), 'evb-optimize-'));
    });

    afterEach(async () => {
        try {
            await persistentContext?.close();
        } finally {
            persistentContext = undefined;
            if (temporaryDirectory) {
                rmSync(temporaryDirectory, { recursive: true, force: true });
            }
        }
    });

    // T3/T4: lossless Save As publishes the accepted staged note and adopts the exact saved bytes.
    // Existing browser-integration lane budget: 120_000 ms, including reopen and the next ordinary Save.
    it('losslessly optimizes the staged Save As frontier and adopts it for the next save', async () => {
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1600,
                height: 900,
            },
        });
        const savedPath = resolve(temporaryDirectory, 'optimized.pdf');
        try {
            const pdf = await PDFDocument.create();
            pdf.addPage([612, 792]).drawText('Lossless frontier fixture', {
                x: 40,
                y: 720,
            });
            pdf.catalog.set(
                PDFName.of('Fixture'),
                pdf.context.obj(
                    Array.from({ length: 2000 }, (_, index) =>
                        pdf.context.register(
                            pdf.context.obj({
                                Index: index,
                                Value: `Reachable fixture dictionary ${index}`,
                            }),
                        ),
                    ),
                ),
            );
            const original = Buffer.from(await pdf.save({ useObjectStreams: false }));
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
            });
            await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            await page.locator('.rail-item', { hasText: 'Settings' }).click();
            const optimize = page.getByRole('switch', {
                name: 'PDF Save As',
                exact: true,
            });
            if ((await optimize.getAttribute('aria-checked')) !== 'true') {
                await optimize.click();
            }
            await expect.poll(() => optimize.getAttribute('aria-checked')).toBe('true');
            await page.waitForFunction(
                () => JSON.parse(localStorage.getItem('evb-viewer:browser:settings') ?? '{}').optimizePdfOnSaveAs === true,
            );
            await openPdfFromChooser(page, {
                name: 'lossless-frontier.pdf',
                mimeType: 'application/pdf',
                buffer: original,
            });
            await page.locator('.page_container--rendered canvas').first().waitFor();
            await addNote(page, 'Accepted staged frontier', {
                x: 200,
                y: 220,
            });
            await page.evaluate(() => {
                const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                const capability = api.getAutomationPlatformCapabilities!().documentFiles;
                const saveAs = capability.savePdfAs.bind(capability);
                capability.savePdfAs = async (working, options, revision) => {
                    const saveOptions = options as { stagedOutput?: { path?: string }; optimizeLossless?: boolean } | undefined;
                    const targetPath = saveOptions?.stagedOutput?.path ?? (working as string);
                    Reflect.set(window, '__qp2FrontierSize', (await capability.statFile(targetPath)).size);
                    Reflect.set(window, '__qp2HasStage', Boolean(saveOptions?.stagedOutput));
                    Reflect.set(window, '__qp2OptimizeRequested', saveOptions?.optimizeLossless);
                    return saveAs(working, options, revision);
                };
            });
            const downloaded = page.waitForEvent('download');
            await page
                .getByRole('button', {
                    name: 'Save options',
                    exact: true,
                })
                .click();
            await page.getByRole('menuitem', { name: /^Save As/u }).click();
            await (await downloaded).saveAs(savedPath);
            const saved = readFileSync(savedPath);
            expect(await page.evaluate(() => Reflect.get(window, '__qp2OptimizeRequested'))).toBe(true);
            expect(saved.toString('latin1')).toMatch(/\/Linearized\s/u);
            expect(saved.length).toBeLessThan(await page.evaluate(() => Number(Reflect.get(window, '__qp2FrontierSize'))));
            expect(await page.evaluate(() => Reflect.get(window, '__qp2HasStage'))).toBe(true);
            const check = await runDesktopQpdfWasm(
                { command: 'check', inputPath: savedPath },
                {
                    allowedExitCodes: [0],
                    commandLabel: 'qpdf(browser-saveas-check)',
                },
            );
            expect(check.exitCode, check.stderr).toBe(0);
            const reopened = await PDFDocument.load(saved);
            expect(reopened.getPageCount()).toBe(1);
            expect(noteTexts(reopened)).toContain('Accepted staged frontier');
            writeFileSync(
                resolve(process.cwd(), '.devkit/qp2-saveas-evidence.json'),
                JSON.stringify(
                    {
                        sourceBytes: original.length,
                        frontierBytes: await page.evaluate(() => Number(Reflect.get(window, '__qp2FrontierSize'))),
                        savedBytes: saved.length,
                        sourceSha256: createHash('sha256').update(original).digest('hex'),
                        savedSha256: createHash('sha256').update(saved).digest('hex'),
                        qpdf: {
                            status: check.exitCode,
                            stdout: check.stdout,
                            stderr: check.stderr,
                        },
                    },
                    null,
                    2,
                ),
            );
            const reopenedPage = await lifecycle.browser.newPage();
            await openPdfFromChooser(reopenedPage, savedPath);
            await expect.poll(() => reopenedPage.locator('.text-layer').first().innerText()).toContain('Lossless frontier fixture');
            await reopenedPage.close();
            await addNote(page, 'After optimized adoption', {
                x: 300,
                y: 320,
            });
            const nextDownload = page.waitForEvent('download');
            await page
                .getByRole('button', {
                    name: 'Save',
                    exact: true,
                })
                .click();
            await (await nextDownload).saveAs(savedPath);
            const next = await PDFDocument.load(readFileSync(savedPath));
            expect(noteTexts(next)).toEqual(new Set(['Accepted staged frontier', 'After optimized adoption']));
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    });
});
