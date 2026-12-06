import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {PDFDocument} from 'pdf-lib';
import {describe, expect, it} from 'vitest';
import type {IBrowserLifecycleTestApi} from './documentLifecycleTestHelpers';
import {
    openPdfFromChooser,
    lifecycle,
    waitForOpenFileReady,
    collectConsoleProblems,
    keepFileChooserInterceptionEnabled,
    addNote,
    noteTexts,
    readDownloadBytes,
} from './documentLifecycleTestHelpers';

describe('browser document lifecycle UI', () => {
    it.each(['single'])(
        'writes the accepted note through browser Save As from %s view',
        async (view) => {
            try {
                const page = await lifecycle.browser.newPage({
                    viewport: {
                        width: 1600,
                        height: 900,
                    },
                });
                const fixture = resolve(process.cwd(), 'tests/fixtures/electron/generated-text.pdf');
                await openPdfFromChooser(page, fixture);
                await page.locator('.page_container--rendered canvas').first().waitFor({timeout: 30000});
                const text = 'Accepted note survives information routes';
                await addNote(page, text, {
                    x: 200,
                    y: 200,
                });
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
                expect(
                    await page
                        .getByRole('button', {
                            name: 'Save',
                            exact: true,
                        })
                        .isEnabled(),
                ).toBe(true);
                const savedContents: string[] = [];
                const downloads: Array<Promise<void>> = [];
                page.on('download', (download) => {
                    const index = downloads.length;
                    downloads.push(
                        (async () => {
                            const path = resolve(process.cwd(), `.devkit/browser-save-as-${process.pid}-${view}-${index}.pdf`);
                            await download.saveAs(path);
                            const bytes = readFileSync(path);
                            const pdf = await PDFDocument.load(bytes);
                            savedContents.push(...noteTexts(pdf));
                            console.info(
                                'SAVE_AS_BYTES',
                                JSON.stringify({
                                    view,
                                    path,
                                    byteLength: bytes.length,
                                    originalChecksum: createHash('sha256').update(readFileSync(fixture)).digest('hex'),
                                    savedChecksum: createHash('sha256').update(bytes).digest('hex'),
                                    savedContents,
                                }),
                            );
                        })(),
                    );
                });
                await page
                    .getByRole('button', {
                        name: 'Save options',
                        exact: true,
                    })
                    .click();
                await page.getByRole('menuitem', {name: /^Save As/u}).click();
                try {
                    await expect.poll(() => savedContents, {timeout: 30000}).toContain(text);
                } finally {
                    await Promise.all(downloads);
                }
            } finally {
                await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
            }
        },
        120000,
    );

    it.each(['save', 'save-as'] as const)(
        'retains a note accepted after the %s frontier for the next save',
        async (mode) => {
            const context = await lifecycle.browser.newContext({
                viewport: {
                    width: 1280,
                    height: 900,
                },
                acceptDownloads: true,
            });
            let page: Awaited<ReturnType<typeof context.newPage>> | undefined;
            try {
                await context.addInitScript(() => {
                    Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                    Reflect.set(window, 'showSaveFilePicker', undefined);
                    sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
                });
                page = await context.newPage();
                const problems = collectConsoleProblems(page);
                await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
                await waitForOpenFileReady(page);
                keepFileChooserInterceptionEnabled(page);
                const pdf = await PDFDocument.create();
                pdf.addPage([612, 792]).drawText('Accepted edits stay in their document', {
                    x: 40,
                    y: 740,
                });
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
                    name: 'save-frontier.pdf',
                    mimeType: 'application/pdf',
                    buffer: Buffer.from(await pdf.save()),
                });
                await page.locator('.page_container--rendered canvas').first().waitFor({timeout: 30000});
                const save = async (as: boolean) => {
                    const download = page!.waitForEvent('download');
                    if (as) {
                        await page!
                            .getByRole('button', {
                                name: 'Save options',
                                exact: true,
                            })
                            .click();
                        await page!.getByRole('menuitem', {name: /^Save As/u}).click();
                    } else {
                        await page!
                            .getByRole('button', {
                                name: 'Save',
                                exact: true,
                            })
                            .click();
                    }
                    return PDFDocument.load(await readDownloadBytes(await download));
                };
                if (mode === 'save') {
                    await save(true);
                    await expect
                        .poll(() =>
                            page!
                                .getByRole('button', {
                                    name: 'Save options',
                                    exact: true,
                                })
                                .isEnabled(),
                        )
                        .toBe(true);
                    await page.evaluate(async () => {
                        const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                        await api.waitForActiveDocumentOpenSettled?.();
                    });
                    await page
                        .locator('.editor-pane.is-active .page_container--rendered [data-pdf-annotation-editor-ready="true"]')
                        .first()
                        .waitFor();
                }
                await addNote(page, 'Before the save frontier', {
                    x: 160,
                    y: 180,
                });
                await expect
                    .poll(() =>
                        page!.evaluate(() => {
                            const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                            return api.readActiveWorkspaceStateValues!<{annotationComments: Array<{text: string}>}>([
                                'annotationComments',
                            ]).annotationComments.map((note) => note.text);
                        }),
                    )
                    .toContain('Before the save frontier');
                await page.evaluate(`(async () => {
                const {getDocumentWorkingCopyCapability} = await import('/_nuxt/utils/platformDocuments.ts');
                const capability = getDocumentWorkingCopyCapability();
                const method = ${JSON.stringify(mode)} === 'save-as' ? 'createWorkingCopyFromPath' : 'parsePdfAnnotations';
                const original = capability[method].bind(capability);
                const held = new Promise(resolve => Reflect.set(window, '__releaseSaveFrontier', resolve));
                capability[method] = async (...args) => {
                    capability[method] = original;
                    const result = ${JSON.stringify(mode)} === 'save' ? await original(...args) : undefined;
                    Reflect.set(window, '__saveFrontierHeld', true);
                    await held;
                    return ${JSON.stringify(mode)} === 'save' ? result : original(...args);
                };
            })()`);
                const first = save(mode === 'save-as');
                await page.waitForFunction(() => Reflect.get(window, '__saveFrontierHeld') === true);
                await addNote(page, 'Accepted after the save frontier', {
                    x: 260,
                    y: 280,
                });
                expect(await page.locator('.pdf-annotation-editor-note').count()).toBe(2);
                await expect
                    .poll(() =>
                        page!.evaluate(() => {
                            const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                            return api.readActiveWorkspaceStateValues!<{annotationComments: Array<{text: string}>}>([
                                'annotationComments',
                            ]).annotationComments.map((note) => note.text);
                        }),
                    )
                    .toContain('Accepted after the save frontier');
                await page.evaluate(() => Reflect.get(window, '__releaseSaveFrontier')());
                const published = noteTexts(await first);
                await expect
                    .poll(() =>
                        page!
                            .getByRole('button', {
                                name: 'Save options',
                                exact: true,
                            })
                            .isEnabled(),
                    )
                    .toBe(true);
                expect(published).toContain('Before the save frontier');
                await expect.poll(() => page!.locator('.pdf-annotation-editor-note').count()).toBe(2);
                if (!published.has('Accepted after the save frontier')) {
                    await expect
                        .poll(() =>
                            page!
                                .getByRole('button', {
                                    name: 'Save',
                                    exact: true,
                                })
                                .isEnabled(),
                        )
                        .toBe(true);
                }
                await page.locator('.pdf-annotation-editor-note').last().click();
                await expect
                    .poll(() =>
                        page!
                            .getByRole('textbox', {
                                name: 'Write annotation note',
                                exact: true,
                            })
                            .inputValue(),
                    )
                    .toBe('Accepted after the save frontier');
                await page
                    .getByRole('button', {
                        name: 'Minimize note',
                        exact: true,
                    })
                    .click();
                expect(noteTexts(await save(published.has('Accepted after the save frontier')))).toEqual(
                    new Set(['Before the save frontier', 'Accepted after the save frontier']),
                );
                await page.locator('.pdf-annotation-editor-note').last().click();
                await page
                    .getByRole('textbox', {
                        name: 'Write annotation note',
                        exact: true,
                    })
                    .fill('Edited after Save As');
                await page
                    .getByRole('button', {
                        name: 'Minimize note',
                        exact: true,
                    })
                    .click();
                expect(noteTexts(await save(false))).toContain('Edited after Save As');
                expect(problems).toEqual([]);
            } finally {
                if (page && !page.isClosed()) {
                    await page.evaluate(() => Reflect.get(window, '__releaseSaveFrontier')?.()).catch(() => undefined);
                }
                await context.close();
            }
        },
        120000,
    );
});
