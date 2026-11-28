import {resolve} from 'node:path';
import {PDFDocument} from 'pdf-lib';
import {describe, expect, it} from 'vitest';
import {
    lifecycle,
    waitForOpenFileReady,
    addNote,
    noteTexts,
    readDownloadBytes,
    settleActiveOpen,
    collectConsoleProblems,
} from './documentLifecycleTestHelpers';
import {createReadingBook, readReadingView} from './documentReadingTestHelpers';

describe('browser document lifecycle UI', () => {
    // T3: Save compares the file's size and modification time with those it opened, so any write
    // elsewhere, including a touch that keeps the bytes, is refused with Save As.
    it.each(['unsampled-edit', 'mtime-only'] as const)(
        'refuses Save to a file changed elsewhere by %s',
        async (scenario) => {
            const context = await lifecycle.browser.newContext({
                viewport: {
                    width: 1280,
                    height: 900,
                },
            });
            const page = await context.newPage();
            const name = 'physical-authority.pdf';
            const note = 'Independent working note';
            const book = await createReadingBook('Physical authority', name);
            // A valid PDF with trailing comments, so a byte at 1 MiB can change without changing its size.
            const changed = scenario === 'unsampled-edit';
            const bytes = changed ? Buffer.concat([book.buffer, Buffer.from('\n%'), Buffer.alloc(17 * 1024 * 1024, 32)]) : book.buffer;
            try {
                await page.addInitScript((fileName) => {
                    Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                    Reflect.set(window, 'showOpenFilePicker', async () => [new File([], fileName)]);
                    Object.defineProperties(File.prototype, {
                        kind: {get: () => 'file'},
                        createWritable: {
                            value: async function (this: File) {
                                const root = await navigator.storage.getDirectory();
                                return (await root.getFileHandle(this.name)).createWritable();
                            },
                        },
                        isSameEntry: {
                            value: async function (this: File, other: FileSystemHandle) {
                                return this.name === other.name;
                            },
                        },
                        getFile: {
                            value: async function (this: File) {
                                const root = await navigator.storage.getDirectory();
                                const file = await (await root.getFileHandle(this.name)).getFile();
                                return new File([await file.arrayBuffer()], this.name, {
                                    type: 'application/pdf',
                                    lastModified: Number(sessionStorage.getItem('physical-mtime') ?? 100),
                                });
                            },
                        },
                    });
                }, name);
                await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
                await waitForOpenFileReady(page);
                await page.evaluate(
                    async ({fileName, content}) => {
                        const root = await navigator.storage.getDirectory();
                        const output = await (await root.getFileHandle(fileName, {create: true})).createWritable();
                        await output.write(Uint8Array.from(atob(content), (character) => character.charCodeAt(0)));
                        await output.close();
                    },
                    {
                        fileName: name,
                        content: bytes.toString('base64'),
                    },
                );
                await page
                    .getByRole('button', {
                        name: 'Open File',
                        exact: true,
                    })
                    .first()
                    .click();
                await expect
                    .poll(async () => (await readReadingView(page)).visibleText, {timeout: 30_000})
                    .toBe('Physical authority page 1');
                await settleActiveOpen(page);
                await addNote(page, note, {
                    x: 90,
                    y: 100,
                });
                await page.evaluate(
                    async ({fileName, changeBytes, position}) => {
                        sessionStorage.setItem('physical-mtime', '200');
                        if (!changeBytes) {
                            return;
                        }
                        const root = await navigator.storage.getDirectory();
                        const handle = await root.getFileHandle(fileName);
                        const output = await handle.createWritable({keepExistingData: true});
                        await output.write({
                            type: 'write',
                            position,
                            data: Uint8Array.of(88),
                        });
                        await output.close();
                    },
                    {
                        fileName: name,
                        changeBytes: changed,
                        position: 1024 * 1024,
                    },
                );
                const save = page.locator('.save-split-primary').first();
                await save.click();
                // Both success and refusal settle the save operation; inspect actual disk bytes.
                await expect.poll(() => save.getAttribute('aria-busy'), {timeout: 15_000}).toBe('false');
                const savedBase64 = await page.evaluate(async (fileName) => {
                    const root = await navigator.storage.getDirectory();
                    const file = await (await root.getFileHandle(fileName)).getFile();
                    return new Promise<string>((resolveRead, rejectRead) => {
                        const reader = new FileReader();
                        reader.onload = () => resolveRead(String(reader.result).split(',')[1]!);
                        reader.onerror = () => rejectRead(reader.error);
                        reader.readAsDataURL(file);
                    });
                }, name);
                const saved = Buffer.from(savedBase64, 'base64');
                if (changed) {
                    expect(saved[1024 * 1024]).toBe(88);
                }
                expect(noteTexts(await PDFDocument.load(Uint8Array.from(saved)))).not.toContain(note);
                expect(await save.isDisabled()).toBe(false);
                // Save As still contains the reader's independent authored work.
                await page
                    .getByRole('button', {
                        name: 'Save options',
                        exact: true,
                    })
                    .click();
                const download = page.waitForEvent('download');
                await page.evaluate(() => Reflect.set(window, 'showSaveFilePicker', undefined));
                await page.getByRole('menuitem', {name: /^Save As/u}).click();
                expect(noteTexts(await PDFDocument.load(await readDownloadBytes(await download)))).toContain(note);
            } finally {
                await context.close();
            }
        },
        120_000,
    );

    it('opens a handle-backed DjVu-to-PDF conversion clean and durable without prompting Save As again', {timeout: 120_000}, async () => {
        const context = await lifecycle.browser.newContext({
            viewport: {
                width: 1280,
                height: 900,
            },
        });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        const outputName = 'bitonal-faint-pencil.pdf';
        try {
            await page.addInitScript((targetName) => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                Reflect.set(window, 'showOpenFilePicker', undefined);
                let savePickerCalls = 0;
                Reflect.set(window, '__getSavePickerCalls', () => savePickerCalls);
                Reflect.set(window, 'showSaveFilePicker', async () => {
                    savePickerCalls += 1;
                    const root = await navigator.storage.getDirectory();
                    const handle = await root.getFileHandle(targetName, {create: true});
                    Object.defineProperties(handle, {
                        queryPermission: {value: async () => 'granted', configurable: true},
                        requestPermission: {value: async () => 'granted', configurable: true},
                    });
                    return handle;
                });
            }, outputName);
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);
            const chooser = page.waitForEvent('filechooser');
            await page.getByRole('button', {name: 'Open File', exact: true}).first().click();
            await (await chooser).setFiles(resolve(process.cwd(), 'tests/fixtures/djvu/sources/bitonal-faint-pencil.djvu'));
            await page.locator('[data-testid="document-page-source-image"]').first().waitFor();

            await page
                .getByRole('button', {name: /Convert to PDF/})
                .filter({visible: true})
                .first()
                .click();
            await page.getByRole('dialog').getByRole('button', {name: 'Convert', exact: true}).click();
            await page.locator('.page_container--rendered canvas').first().waitFor();
            await settleActiveOpen(page);

            const save = page.locator('.save-split-primary').first();
            expect(await save.isDisabled()).toBe(true);
            const state = await page.evaluate(async () => {
                const api = Reflect.get(window, '__evbTestApi') as {
                    readActiveWorkspaceStateValues?: (keys: string[]) => Record<string, unknown>;
                };
                const workspace = api?.readActiveWorkspaceStateValues?.(['requiresSaveAsOnFirstSave', 'originalPath']);
                const parsedRecent = JSON.parse(window.localStorage.getItem('evb-viewer:browser:recentFiles') ?? '[]') as
                    Array<{originalPath?: string}> | {files?: Array<{originalPath?: string}>};
                const recent = Array.isArray(parsedRecent) ? parsedRecent : (parsedRecent.files ?? []);
                const storedHandleKeys = await new Promise<string[]>((resolveKeys, rejectKeys) => {
                    const request = indexedDB.open('evb-viewer-file-handles', 1);
                    request.onupgradeneeded = () => {
                        if (!request.result.objectStoreNames.contains('handles')) {
                            request.result.createObjectStore('handles');
                        }
                    };
                    request.onerror = () => rejectKeys(request.error);
                    request.onsuccess = () => {
                        const tx = request.result.transaction('handles', 'readonly');
                        const keysReq = tx.objectStore('handles').getAllKeys();
                        tx.oncomplete = () => {
                            request.result.close();
                            resolveKeys(keysReq.result.map(String));
                        };
                        tx.onerror = () => {
                            request.result.close();
                            rejectKeys(tx.error);
                        };
                    };
                });
                return {
                    savePickerCalls: (Reflect.get(window, '__getSavePickerCalls') as () => number)(),
                    workspace,
                    recentPaths: recent.map((entry) => entry.originalPath),
                    storedHandleKeys,
                };
            });
            expect(state.savePickerCalls).toBe(1);
            expect(state.workspace?.requiresSaveAsOnFirstSave).toBe(false);
            expect(state.recentPaths).toContain(state.workspace?.originalPath);
            const expectedHandleKey = String(state.workspace?.originalPath ?? '')
                .replace(/^browser:\/\/documents\//u, '')
                .split('/')[0];
            expect(state.storedHandleKeys).toContain(expectedHandleKey);

            const writtenBase64 = await page.evaluate(async (targetName) => {
                const root = await navigator.storage.getDirectory();
                const file = await (await root.getFileHandle(targetName)).getFile();
                return new Promise<string>((resolveRead, rejectRead) => {
                    const reader = new FileReader();
                    reader.onload = () => resolveRead(String(reader.result).split(',')[1]!);
                    reader.onerror = () => rejectRead(reader.error);
                    reader.readAsDataURL(file);
                });
            }, outputName);
            const pdf = await PDFDocument.load(Buffer.from(writtenBase64, 'base64'));
            expect(pdf.getPageCount()).toBeGreaterThanOrEqual(1);
            expect(problems).toEqual([]);
        } finally {
            await context.close();
        }
    });

    it('saves an unmodified handle-backed PDF over the same file with Save As without NotReadableError', {timeout: 120_000}, async () => {
        const context = await lifecycle.browser.newContext({
            viewport: {
                width: 1280,
                height: 900,
            },
        });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        const name = 'same-file-save-as.pdf';
        const book = await createReadingBook('Same file Save As', name);
        try {
            await page.addInitScript((fileName) => {
                Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                let generation = 0;
                let fileModifiedAt = 100;
                let writeClosedCount = 0;
                Reflect.set(window, '__getWriteClosedCount', () => writeClosedCount);
                const makeSnapshotFile = (rawBytes: Uint8Array, snapshotGeneration: number) => {
                    const file = new File([rawBytes.slice()], fileName, {type: 'application/pdf', lastModified: fileModifiedAt});
                    const assertCurrent = () => {
                        if (snapshotGeneration !== generation) {
                            throw new DOMException(
                                'The requested file could not be read, typically due to permission problems that have occurred after a reference to a file was acquired.',
                                'NotReadableError',
                            );
                        }
                    };
                    const originalArrayBuffer = file.arrayBuffer.bind(file);
                    const originalSlice = file.slice.bind(file);
                    const originalStream = file.stream.bind(file);
                    Object.defineProperties(file, {
                        arrayBuffer: {
                            value: async () => {
                                assertCurrent();
                                return originalArrayBuffer();
                            },
                        },
                        slice: {
                            value: (...args: Parameters<Blob['slice']>) => {
                                assertCurrent();
                                return originalSlice(...args);
                            },
                        },
                        stream: {
                            value: () => {
                                assertCurrent();
                                return originalStream();
                            },
                        },
                    });
                    return file;
                };
                const makeHandle = () => {
                    const handle = new File([], fileName);
                    Object.defineProperties(handle, {
                        kind: {get: () => 'file', configurable: true},
                        queryPermission: {value: async () => 'granted', configurable: true},
                        requestPermission: {value: async () => 'granted', configurable: true},
                        isSameEntry: {
                            value: async (other: FileSystemHandle) => other.name === fileName,
                            configurable: true,
                        },
                        createWritable: {
                            value: async () => {
                                // Opening a writable stream on the same OS file invalidates earlier File snapshots.
                                generation += 1;
                                const root = await navigator.storage.getDirectory();
                                const opfsWritable = await (await root.getFileHandle(fileName, {create: true})).createWritable();
                                return {
                                    write: async (chunk: Blob | BufferSource) => {
                                        if (chunk instanceof Blob) {
                                            const buf = await chunk.arrayBuffer();
                                            await opfsWritable.write(buf);
                                            return;
                                        }
                                        await opfsWritable.write(chunk);
                                    },
                                    close: async () => {
                                        await opfsWritable.close();
                                        fileModifiedAt += 100;
                                        writeClosedCount += 1;
                                    },
                                    abort: () => opfsWritable.abort(),
                                };
                            },
                            configurable: true,
                        },
                        getFile: {
                            value: async () => {
                                const root = await navigator.storage.getDirectory();
                                const opfsFile = await (await root.getFileHandle(fileName)).getFile();
                                return makeSnapshotFile(new Uint8Array(await opfsFile.arrayBuffer()), generation);
                            },
                            configurable: true,
                        },
                    });
                    return handle;
                };
                Reflect.set(window, 'showOpenFilePicker', async () => [makeHandle()]);
                Reflect.set(window, 'showSaveFilePicker', async () => {
                    // Selecting "Replace" on the same file in Chrome can invalidate pre-picker File snapshots.
                    generation += 1;
                    return makeHandle();
                });
            }, name);
            await page.goto(lifecycle.origin, {waitUntil: 'domcontentloaded'});
            await waitForOpenFileReady(page);
            await page.evaluate(
                async ({fileName, content}) => {
                    const root = await navigator.storage.getDirectory();
                    const output = await (await root.getFileHandle(fileName, {create: true})).createWritable();
                    await output.write(Uint8Array.from(atob(content), (character) => character.charCodeAt(0)));
                    await output.close();
                },
                {fileName: name, content: book.buffer.toString('base64')},
            );
            await page.getByRole('button', {name: 'Open File', exact: true}).first().click();
            await expect.poll(async () => (await readReadingView(page)).visibleText, {timeout: 30_000}).toBe('Same file Save As page 1');
            await settleActiveOpen(page);

            await page.getByRole('button', {name: 'Save options', exact: true}).click();
            await page.getByRole('menuitem', {name: /^Save As/u}).click();
            await expect
                .poll(() => page.evaluate(() => (Reflect.get(window, '__getWriteClosedCount') as () => number)()), {timeout: 15_000})
                .toBe(1);
            await settleActiveOpen(page);
            await expect.poll(async () => (await readReadingView(page)).visibleText, {timeout: 30_000}).toBe('Same file Save As page 1');

            expect(problems).toEqual([]);
            const savedBase64 = await page.evaluate(async (fileName) => {
                const root = await navigator.storage.getDirectory();
                const file = await (await root.getFileHandle(fileName)).getFile();
                return new Promise<string>((resolveRead, rejectRead) => {
                    const reader = new FileReader();
                    reader.onload = () => resolveRead(String(reader.result).split(',')[1]!);
                    reader.onerror = () => rejectRead(reader.error);
                    reader.readAsDataURL(file);
                });
            }, name);
            const expectedPageCount = (await PDFDocument.load(book.buffer)).getPageCount();
            const savedPdf = await PDFDocument.load(Buffer.from(savedBase64, 'base64'));
            expect(savedPdf.getPageCount()).toBe(expectedPageCount);
        } finally {
            await context.close();
        }
    });
});
