import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { PDFDocument, PDFArray, PDFDict, PDFName, PDFString, PDFHexString } from 'pdf-lib';
import { describe, expect, it } from 'vitest';
import {
    lifecycle,
    waitForOpenFileReady,
    collectConsoleProblems,
    keepFileChooserInterceptionEnabled,
    openPdfFromChooser,
} from './documentLifecycleTestHelpers';

describe('browser document lifecycle UI', () => {
    it('retains an editable text draft when native appearance fails after a pointer move', async () => {
        const canvasFailure = '[pdf-renderer] Failed to render PDF page stage {pageNumber: 1, stage: canvas,';
        const evidenceDir = resolve(process.cwd(), `.devkit/browser-refused-text-pointer-${process.pid}`);
        mkdirSync(evidenceDir, { recursive: true });
        const fixture = resolve(process.cwd(), 'tests/fixtures/electron/semtext/unfilled-black-c.pdf');
        const originalText = 'Foreign bordered label';
        const draft = 'Recoverable refused move café';
        const refusal = 'Controlled text appearance refusal';
        const page = await lifecycle.browser.newPage({
            viewport: {
                width: 1_200,
                height: 900,
            },
        });
        const problems = collectConsoleProblems(page);
        try {
            // Hold one real appearance request, then deliver the worker's normal
            // failure envelope after trusted pointerup has joined its completion.
            await page.addInitScript((message: string) => {
                const held: Array<() => void> = [];
                const responses: Array<{
                    id: unknown;
                    type: unknown;
                    ok: unknown;
                }> = [];
                const state = {
                    armed: false,
                    appearances: 0,
                    failures: 0,
                    held,
                    responses,
                };
                Reflect.set(window, '__refusedTextPointerAppearance', state);
                const NativeWorker = window.Worker;
                window.Worker = new Proxy(NativeWorker, {
                    construct(Target, args) {
                        const worker: Worker = Reflect.construct(Target, args);
                        const workerUrl = String(args[0]);
                        const workerName = typeof args[1] === 'object' && args[1] !== null ? Reflect.get(args[1], 'name') : undefined;
                        if (!workerUrl.includes('engine.worker') && workerName !== 'Document engine') {
                            return worker;
                        }
                        let appearanceId: number | null = null;
                        worker.addEventListener('message', (event) => {
                            const response: unknown = event.data;
                            if (appearanceId === null || typeof response !== 'object' || response === null) {
                                return;
                            }
                            const responseType = Reflect.get(response, 'type');
                            if (responseType !== 'result' && responseType !== 'error') {
                                return;
                            }
                            responses.push({
                                id: appearanceId,
                                type: 'textBoxAppearance',
                                ok: responseType === 'result',
                            });
                        });
                        const post = worker.postMessage.bind(worker);
                        worker.postMessage = (request: unknown, transfer?: Transferable[] | StructuredSerializeOptions) => {
                            const job = typeof request === 'object' && request !== null ? Reflect.get(request, 'job') : null;
                            const options = typeof job === 'object' && job !== null ? Reflect.get(job, 'options') : null;
                            if (
                                typeof job === 'object' &&
                                job !== null &&
                                Reflect.get(job, 'kind') === 'pdf-operation' &&
                                typeof options === 'object' &&
                                options !== null &&
                                Reflect.get(options, 'operation') === 'textBoxAppearance'
                            ) {
                                state.appearances += 1;
                                appearanceId = state.appearances;
                                if (state.armed) {
                                    state.armed = false;
                                    held.push(() => {
                                        state.failures += 1;
                                        worker.dispatchEvent(
                                            new MessageEvent('message', {
                                                data: {
                                                    type: 'error',
                                                    code: 'native-failure',
                                                    message,
                                                },
                                            }),
                                        );
                                    });
                                    return;
                                }
                            }
                            if (Array.isArray(transfer)) {
                                post(request, transfer);
                            } else {
                                post(request, transfer);
                            }
                        };
                        return worker;
                    },
                });
            }, refusal);
            await openPdfFromChooser(page, fixture);
            const box = page.locator('.editor-pane.is-active .pdf-annotation-editor-text-box');
            await box.waitFor({ state: 'visible' });
            expect(await box.getAttribute('aria-label')).toBe(originalText);
            await box.dblclick();
            const editor = box.locator('[contenteditable="true"]');
            await editor.waitFor({ state: 'visible' });
            // Control+A selects all only off macOS; on a Mac it moves to the line start.
            await editor.press('ControlOrMeta+A');
            await page.keyboard.type(draft);
            expect(await editor.textContent()).toBe(draft);
            await page.evaluate(async () => {
                await document.fonts.ready;
                await new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done())));
            });
            await page.waitForFunction(() => {
                const state = Reflect.get(window, '__refusedTextPointerAppearance');
                return (
                    state.appearances ===
                    state.responses.filter((response: { type: unknown }) => response.type === 'textBoxAppearance').length
                );
            });
            await page.evaluate(() => {
                Reflect.get(window, '__refusedTextPointerAppearance').armed = true;
            });
            await page.keyboard.press('Control+Enter');
            await page.waitForFunction(() => Reflect.get(window, '__refusedTextPointerAppearance').held.length === 1);
            const before = await box.boundingBox();
            if (!before) {
                throw new Error('The pending text frame is not visible');
            }
            const grip = page.locator('.editor-pane.is-active [data-pdf-annotation-move-handle]');
            const start = await grip.evaluate((element) => {
                const rect = element.getBoundingClientRect();
                const x = rect.x + rect.width / 2;
                const y = rect.y + rect.height / 2;
                if (!element.contains(document.elementFromPoint(x, y))) {
                    throw new Error('The move grip is obstructed');
                }
                return {
                    x,
                    y,
                };
            });
            await page.mouse.move(start.x, start.y);
            await page.mouse.down();
            await page.mouse.move(start.x + 34, start.y + 22, { steps: 6 });
            const preview = await box.boundingBox();
            expect(preview!.x - before.x).toBeCloseTo(34, 1);
            expect(preview!.y - before.y).toBeCloseTo(22, 1);
            await page.mouse.up();
            expect(await box.getAttribute('aria-label')).toBe(originalText);
            await page.screenshot({ path: resolve(evidenceDir, 'pointerup-held.png') });
            await page.evaluate(() => {
                Reflect.get(window, '__refusedTextPointerAppearance')
                    .held.splice(0)
                    .forEach((fail: () => void) => fail());
            });
            await page.waitForFunction(() =>
                Reflect.get(window, '__refusedTextPointerAppearance').responses.some((response: { ok: unknown }) => response.ok === false),
            );
            await page.evaluate(() => new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done()))));
            await page.screenshot({ path: resolve(evidenceDir, 'appearance-refused.png') });
            expect(
                await page.getByRole('alert').filter({ hasText: 'Unable to load the document workspace' }).count(),
                'Native appearance refusal must not escape into the workspace crash boundary',
            ).toBe(0);
            expect(await editor.textContent()).toBe(draft);
            expect(await box.getAttribute('class')).toContain('is-editing');
            expect(await box.getAttribute('aria-label')).toBe(originalText);
            const refused = await box.boundingBox();
            expect(refused!.x).toBeCloseTo(before.x, 1);
            expect(refused!.y).toBeCloseTo(before.y, 1);
            expect(problems.filter((problem) => !problem.includes(canvasFailure))).toEqual([]);
            expect(problems.filter((problem) => problem.includes(canvasFailure))).toHaveLength(1);

            await editor.click();
            await editor.press(process.platform === 'darwin' ? 'Meta+ArrowRight' : 'End');
            await page.keyboard.type('!');
            expect(await editor.textContent()).toBe(`${draft}!`);
            const download = page.waitForEvent('download');
            await page.locator('.save-split-primary:visible').first().click();
            const savedPath = resolve(evidenceDir, 'recovered.pdf');
            await (await download).saveAs(savedPath);
            const readTextBox = async (path: string) => {
                const pdf = await PDFDocument.load(readFileSync(path));
                const annotation = pdf
                    .getPage(0)
                    .node.lookup(PDFName.of('Annots'), PDFArray)
                    .asArray()
                    .map((ref) => pdf.context.lookup(ref, PDFDict))
                    .find((value) => value.get(PDFName.of('Subtype'))?.toString() === '/FreeText')!;
                return {
                    text: annotation.lookup(PDFName.of('Contents'), PDFString, PDFHexString).decodeText(),
                    rect: annotation
                        .lookup(PDFName.of('Rect'), PDFArray)
                        .asArray()
                        .map((value) => Number(value.toString())),
                };
            };
            const source = await readTextBox(fixture);
            const saved = await readTextBox(savedPath);
            expect(saved.text).toBe(`${draft}!`);
            expect(saved.rect[0]).toBe(source.rect[0]);
            expect(saved.rect[3]).toBe(source.rect[3]);
            const reopened = await lifecycle.browser.newPage({
                viewport: {
                    width: 1_200,
                    height: 900,
                },
            });
            const reopenedProblems = collectConsoleProblems(reopened);
            await openPdfFromChooser(reopened, savedPath);
            const reopenedBox = reopened.locator('.pdf-annotation-editor-text-box');
            await reopenedBox.waitFor({ state: 'visible' });
            expect(await reopenedBox.getAttribute('aria-label')).toBe(`${draft}!`);
            await reopened.screenshot({ path: resolve(evidenceDir, 'reopened.png') });
            expect(reopenedProblems).toEqual([]);
            expect(problems.filter((problem) => !problem.includes(canvasFailure))).toEqual([]);
        } finally {
            writeFileSync(resolve(evidenceDir, 'console.json'), JSON.stringify(problems, null, 2));
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    });

    it('imports every note when the annotation parse output exceeds 16 MiB', async () => {
        // Desktop reads its parse output without a total byte limit, so the
        // browser lists all 2,500 notes whose parse output is about 21 MB.
        const noteCount = 2_500;
        const pdf = await PDFDocument.create();
        const text = 'Long imported note text. '.repeat(320);
        for (let pageIndex = 0; pageIndex < 10; pageIndex += 1) {
            const pdfPage = pdf.addPage([612, 792]);
            pdfPage.node.set(
                PDFName.of('Annots'),
                pdf.context.obj(
                    Array.from({ length: noteCount / 10 }, (_, index) => {
                        const x = 20 + (index % 25) * 22;
                        const y = 20 + Math.floor(index / 25) * 70;
                        return pdf.context.register(
                            pdf.context.obj({
                                Type: 'Annot',
                                Subtype: 'Text',
                                Rect: [x, y, x + 18, y + 18],
                                Contents: PDFHexString.fromText(`Note ${pageIndex * (noteCount / 10) + index + 1}. ${text}`),
                                T: PDFString.of('Importer'),
                                NM: PDFString.of(`imported-note-${pageIndex}-${index}`),
                                M: PDFString.of('D:20260101000000Z'),
                                Open: false,
                            }),
                        );
                    }),
                ),
            );
        }
        try {
            const page = await lifecycle.browser.newPage({
                viewport: {
                    width: 1_280,
                    height: 900,
                },
            });
            await page.addInitScript(() => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showSaveFilePicker', undefined);
                window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
            });
            await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            keepFileChooserInterceptionEnabled(page);

            const chooserPromise = page.waitForEvent('filechooser');
            await page
                .getByRole('button', {
                    name: 'Open File',
                    exact: true,
                })
                .first()
                .click();
            await (
                await chooserPromise
            ).setFiles({
                name: 'many-long-notes.pdf',
                mimeType: 'application/pdf',
                buffer: Buffer.from(await pdf.save({ useObjectStreams: true })),
            });
            await page.locator('.page_container--rendered canvas').first().waitFor({
                state: 'visible',
                timeout: 60_000,
            });
            await page
                .getByRole('button', {
                    name: 'Toggle Sidebar',
                    exact: true,
                })
                .click();
            await page
                .getByRole('tab', {
                    name: 'Annotations',
                    exact: true,
                })
                .click();
            await expect
                .poll(() => page.locator('.notes-list-header .notes-count:visible').first().textContent(), { timeout: 120_000 })
                .toBe(`(${noteCount})`);
        } finally {
            await Promise.all(lifecycle.browser.contexts().map((context) => context.close()));
        }
    });
});
