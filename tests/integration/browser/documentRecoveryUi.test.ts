import {mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {PDFDocument, PDFArray, PDFDict, PDFName, PDFString, PDFHexString, StandardFonts} from 'pdf-lib';
import {describe, expect, it} from 'vitest';
import type {IBrowserLifecycleTestApi} from './documentLifecycleTestHelpers';
import {
    readRecoveries,
    lifecycle,
    readPersistedDocumentBytes,
    waitForOpenFileReady,
    collectConsoleProblems,
    keepFileChooserInterceptionEnabled,
} from './documentLifecycleTestHelpers';

describe('browser document lifecycle UI', () => {
    it('recovers the current note draft while document note updates keep rejecting', async () => {
        const pdf = await PDFDocument.create();
        pdf.setCreationDate(new Date('2026-01-01T00:00:00Z'));
        pdf.setModificationDate(new Date('2026-01-01T00:00:00Z'));
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        pdf.addPage([612, 792]).drawText('Sustained note failure recovery', {
            x: 40,
            y: 740,
            font,
            size: 16,
        });
        const bytes = Buffer.from(await pdf.save());
        const evidenceDir = resolve(process.cwd(), `.devkit/lane-a-1108/app-${process.pid}`);
        mkdirSync(evidenceDir, {recursive: true});
        writeFileSync(resolve(evidenceDir, 'source.pdf'), bytes);
        const observations: unknown[] = [];
        try {
            for (const retained of [false, true]) {
                const context = await lifecycle.browser.newContext({
                    viewport: {
                        width: 1280,
                        height: 800,
                    },
                });
                let problems: string[] = [];
                try {
                    const page = await context.newPage();
                    problems = collectConsoleProblems(page);
                    // Fault setup only; note input and restored Save As remain trusted.
                    await page.route('**/composables/useWorkspaceAnnotationSession.ts*', async (route) => {
                        const response = await route.fetch();
                        const body = await response.text();
                        const marker = 'const comment = resolveNoteComment(annotationId);';
                        if (!body.includes(marker)) {
                            throw new Error('Document note update fault seam was not found');
                        }
                        await route.fulfill({
                            response,
                            body: body.replace(
                                marker,
                                'if (Reflect.get(window, "__noteRecoveryFailure")) throw new Error("1108 sustained note update rejection"); ' +
                                    marker,
                            ),
                        });
                    });
                    await page.addInitScript(() => {
                        Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                        Reflect.set(window, '__noteRecoveryFailure', true);
                        Reflect.set(window, 'showSaveFilePicker', undefined);
                        sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
                    });
                    await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
                    await waitForOpenFileReady(page);
                    await page.evaluate(() => Reflect.set(window, '__noteRecoveryFailure', false));
                    keepFileChooserInterceptionEnabled(page);
                    const chooser = page.waitForEvent('filechooser');
                    await page
                        .getByRole('button', {
                            name: 'Open File',
                            exact: true,
                        })
                        .first()
                        .click();
                    await (
                        await chooser
                    ).setFiles({
                        name: 'sustained-note.pdf',
                        mimeType: 'application/pdf',
                        buffer: bytes,
                    });
                    await page.locator('.page_container--rendered canvas').first().waitFor({state: 'visible'});
                    await page
                        .getByRole('button', {
                            name: 'Place a sticky note on the page.',
                            exact: true,
                        })
                        .click();
                    const bounds = await page.locator('.page_container[data-page="1"]').first().boundingBox();
                    if (!bounds) {
                        throw new Error('The first PDF page is not visible');
                    }
                    await page.mouse.click(bounds.x + 200, bounds.y + 200);
                    const input = page.getByRole('textbox', {
                        name: 'Write annotation note',
                        exact: true,
                    });
                    if (retained) {
                        await input.fill('Previously accepted text');
                        await page
                            .getByRole('button', {
                                name: 'Minimize note',
                                exact: true,
                            })
                            .click();
                        await expect
                            .poll(
                                async () => {
                                    for (const recovery of await readRecoveries(page, '/Text')) {
                                        if (recovery.notes.has('Previously accepted text')) {
                                            observations.push({
                                                retained,
                                                retainedSavedText: 'Previously accepted text',
                                            });
                                            writeFileSync(
                                                resolve(evidenceDir, 'retained-before-failure.pdf'),
                                                Uint8Array.from(recovery.bytes),
                                            );
                                            return true;
                                        }
                                    }
                                    return false;
                                },
                                {timeout: 15_000},
                            )
                            .toBe(true);
                        await page
                            .getByRole('button', {
                                name: 'Open Note',
                                exact: true,
                            })
                            .click();
                    }
                    const draft = retained ? 'Protected newer draft over an older snapshot' : 'Protected draft without a previous snapshot';
                    await page.evaluate(() => Reflect.set(window, '__noteRecoveryFailure', true));
                    await input.fill(draft);
                    await page.waitForFunction(() =>
                        document.querySelector('.app-toast-failure')?.textContent?.includes('1108 sustained note update rejection'),
                    );
                    await page.screenshot({path: resolve(evidenceDir, `failure-${String(retained)}.png`)});
                    await expect
                        .poll(
                            async () => {
                                const records = await readRecoveries(page);
                                observations.push({
                                    retained,
                                    records,
                                });
                                return records.some((record) =>
                                    record.checkpoint.tabs.some(
                                        (tab) =>
                                            tab.isDirty &&
                                            tab.workingCopyRef &&
                                            tab.annotationRecovery?.payload?.drafts.some((value) => value.text === draft),
                                    ),
                                );
                            },
                            {timeout: 15_000},
                        )
                        .toBe(true);
                    await page.screenshot({path: resolve(evidenceDir, `protected-${String(retained)}.png`)});
                    // Renderer restart retains the durable browser owner and database.
                    // The fault remains active in the restarted renderer.
                    await page.reload({waitUntil: 'domcontentloaded'});
                    await waitForOpenFileReady(page);
                    await page.locator('.page_container--rendered canvas').first().waitFor({state: 'visible'});
                    await expect.poll(() => input.inputValue()).toBe(draft);
                    await page.screenshot({path: resolve(evidenceDir, `restored-${String(retained)}.png`)});
                    await page.evaluate(() => Reflect.set(window, '__noteRecoveryFailure', false));
                    await page
                        .getByRole('button', {
                            name: 'Minimize note',
                            exact: true,
                        })
                        .click();
                    const download = page.waitForEvent('download');
                    await page
                        .getByRole('button', {
                            name: 'Save options',
                            exact: true,
                        })
                        .click();
                    await page.getByRole('menuitem', {name: /^Save As/u}).click();
                    const savedPath = resolve(evidenceDir, `restored-${String(retained)}.pdf`);
                    await (await download).saveAs(savedPath);
                    const saved = await PDFDocument.load(readFileSync(savedPath));
                    const annots = saved.getPage(0).node.lookupMaybe(PDFName.of('Annots'), PDFArray);
                    const texts: string[] = [];
                    for (let index = 0; index < (annots?.size() ?? 0); index += 1) {
                        const annotation = annots!.lookup(index, PDFDict);
                        if (annotation.lookupMaybe(PDFName.of('Subtype'), PDFName)?.asString() !== '/Text') {
                            continue;
                        }
                        const text = annotation.lookupMaybe(PDFName.of('Contents'), PDFString, PDFHexString);
                        if (text) {
                            texts.push(text.decodeText());
                        }
                    }
                    expect(texts).toEqual([draft]);
                    expect(problems.filter((problem) => !problem.includes('1108 sustained note update rejection'))).toEqual([]);
                    observations.push({
                        retained,
                        restoredDraft: draft,
                        savedTexts: texts,
                        problems,
                    });
                } finally {
                    observations.push({
                        retained,
                        problems,
                    });
                    await context.close();
                }
            }
        } finally {
            writeFileSync(resolve(evidenceDir, 'observations.json'), JSON.stringify(observations, null, 2));
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }, 120_000);

    // T2/T3, issue #1027: accepted note text reaches recovery bytes, and its
    // icon reaches the printed canvas while the original remains unsaved.
    it('materializes an unsaved note for browser recovery and print without saving the original', async () => {
        try {
            const page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1_280,
                    height: 800,
                },
            });
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showSaveFilePicker', undefined);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
                // Observe the system-print boundary in every frame without
                // opening a native dialog. The page image is the printed artifact.
                window.print = () => {
                    const canvases = [...document.querySelectorAll<HTMLImageElement>('.browser-print-page img')].map((image) => {
                        const canvas = document.createElement('canvas');
                        canvas.width = image.naturalWidth;
                        canvas.height = image.naturalHeight;
                        canvas.getContext('2d')?.drawImage(image, 0, 0);
                        return canvas;
                    });
                    let yellowPixels = 0;
                    for (const canvas of canvases) {
                        const pixels = canvas.getContext('2d')?.getImageData(0, 0, canvas.width, canvas.height).data;
                        if (!pixels) {
                            throw new Error('The print canvas has no pixels');
                        }
                        for (let index = 0; index < pixels.length; index += 4) {
                            if (pixels[index]! > 150 && pixels[index + 1]! > 100 && pixels[index + 2]! < 100) {
                                yellowPixels += 1;
                            }
                        }
                    }
                    Reflect.set(window.top!, '__printedNote', {
                        pages: canvases.length,
                        yellowPixels,
                    });
                };
            });
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);
            const chooser = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            // A clean document isolates a newly created /Text note from
            // foreign annotations whose missing appearances have other causes.
            const pdf = await PDFDocument.create();
            const font = await pdf.embedFont(StandardFonts.Helvetica);
            pdf.addPage([612, 792]).drawText('Browser sticky-note print regression', {
                x: 72,
                y: 720,
                font,
                size: 18,
            });
            await (
                await chooser
            ).setFiles({
                name: 'browser-note-print.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(await pdf.save()),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({timeout: 30_000});
            await page
                .getByRole('button', {
                    name: 'Place a sticky note on the page.',
                    exact: true,
                })
                .click();
            const bounds = await page.locator('.page_container[data-page="1"]').first().boundingBox();
            if (!bounds) {
                throw new Error('The first PDF page is not visible');
            }
            await page.mouse.click(bounds.x + 200, bounds.y + 200);
            const text = 'Recovery descriptor regression note';
            await page
                .getByRole('textbox', {
                    name: 'Write annotation note',
                    exact: true,
                })
                .fill(text);
            await page
                .getByRole('button', {
                    name: 'Minimize note',
                    exact: true,
                })
                .click();
            await page
                .getByRole('button', {
                    name: 'Open Note',
                    exact: true,
                })
                .click();
            expect(
                await page
                    .getByRole('textbox', {
                        name: 'Write annotation note',
                        exact: true,
                    })
                    .inputValue(),
            ).toBe(text);
            await page
                .getByRole('button', {
                    name: 'Minimize note',
                    exact: true,
                })
                .click();
            await page
                .getByRole('button', {
                    name: 'Print',
                    exact: true,
                })
                .click();
            await page
                .getByRole('button', {
                    name: 'Print...',
                    exact: true,
                })
                .click();
            await expect
                .poll(() => page.evaluate(() => Reflect.get(window, '__printedNote')?.yellowPixels ?? 0), {timeout: 15_000})
                .toBeGreaterThan(50);
            expect(await page.evaluate(() => Reflect.get(window, '__printedNote').pages)).toBeGreaterThan(0);
            // The note is in the window's recovery, and the original file's stored bytes are as they were.
            await expect
                .poll(async () => (await readRecoveries(page)).some((record) => record.notes.has(text)), {timeout: 15_000})
                .toBe(true);
            const sourceRef = await page.evaluate(
                () =>
                    (Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi).readActiveWorkspaceStateValues?.<{
                        originalPath: string;
                    }>(['originalPath']).originalPath,
            );
            const encoded = [...text].map((character) => character.charCodeAt(0).toString(16).padStart(4, '0')).join('');
            expect(
                new TextDecoder().decode(Uint8Array.from(await readPersistedDocumentBytes(page, sourceRef!))).toLowerCase(),
            ).not.toContain(encoded);
            expect(
                await page
                    .getByRole('button', {
                        name: 'Save',
                        exact: true,
                    })
                    .isEnabled(),
            ).toBe(true);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    }, 90_000);
});
