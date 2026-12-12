import { PDFDocument } from 'pdf-lib';
import type { Page } from 'playwright';
import { describe, expect, it } from 'vitest';
import {
    lifecycle,
    waitForOpenFileReady,
    addNote,
    noteTexts,
    readDownloadBytes,
    settleActiveOpen,
    collectConsoleProblems,
} from './documentLifecycleTestHelpers';
import { createReadingBook, readReadingView } from './documentReadingTestHelpers';

async function openPhysicalBook(page: Page, name: string, bytes: Buffer) {
    await page.addInitScript((fileName) => {
        Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
        Reflect.set(window, 'showOpenFilePicker', async () => [new File([], fileName)]);
        Object.defineProperties(File.prototype, {
            kind: { get: () => 'file' },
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
    await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
    await waitForOpenFileReady(page);
    await page.evaluate(
        async ({ fileName, content }) => {
            const root = await navigator.storage.getDirectory();
            const output = await (await root.getFileHandle(fileName, { create: true })).createWritable();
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
    await expect.poll(async () => (await readReadingView(page)).visibleText, { timeout: 30_000 }).toBe('Physical authority page 1');
    await settleActiveOpen(page);
}

async function readPhysicalBook(page: Page, name: string) {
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
    return Buffer.from(savedBase64, 'base64');
}

describe('browser document lifecycle UI', () => {
    it('renders new pages and thumbnails after an annotation save changes a path-backed revision', async () => {
        const context = await lifecycle.browser.newContext({ viewport: { width: 1280, height: 900 } });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        const name = 'path-backed-save.pdf';
        const note = 'Note on a large working copy';
        try {
            const book = await createReadingBook('Physical authority', name);
            const pdf = await PDFDocument.load(book.buffer);
            // Keep the xref at EOF and exceed the viewer's 16 MiB direct binary limit.
            pdf.context.register(pdf.context.stream(new Uint8Array(17 * 1024 * 1024)));
            await openPhysicalBook(page, name, Buffer.from(await pdf.save({ useObjectStreams: false })));
            await addNote(page, note, { x: 90, y: 100 });
            const save = page.locator('.save-split-primary').first();
            await save.click();
            await expect.poll(() => save.isDisabled(), { timeout: 15_000 }).toBe(true);
            await expect.poll(() => save.getAttribute('aria-busy'), { timeout: 15_000 }).toBe('false');
            expect(noteTexts(await PDFDocument.load(await readPhysicalBook(page, name)))).toContain(note);
            await settleActiveOpen(page);
            await page.locator('.page_container[data-page="6"]').first().scrollIntoViewIfNeeded();
            await expect.poll(async () => (await readReadingView(page)).visibleText, { timeout: 30_000 }).toBe('Physical authority page 6');
            const canvas = page.locator('.page_container--rendered[data-page="6"] .page_canvas__render-layer canvas').first();
            const width = await canvas.evaluate((node: HTMLCanvasElement) => node.width);
            expect(width).toBeGreaterThan(0);
            await page
                .getByRole('button', { name: /zoom in/iu })
                .first()
                .click();
            await expect.poll(() => canvas.evaluate((node: HTMLCanvasElement) => node.width), { timeout: 15_000 }).toBeGreaterThan(width);
            if (!(await page.locator('[data-testid="document-thumbnail-list"]').first().isVisible())) {
                await page.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            }
            const thumb = page.locator('[data-thumbnail-page="6"]').first();
            await thumb.scrollIntoViewIfNeeded();
            await thumb.locator('canvas, img').first().waitFor({ state: 'visible' });
            expect(await thumb.getAttribute('data-thumbnail-render-error')).toBeNull();
            expect(problems).toEqual([]);
        } finally {
            await context.close();
        }
    });

    // T3: Save compares the file's size and modification time with those it opened, so any write
    // elsewhere, including a touch that keeps the bytes, is refused with Save As.
    it.each(['unsampled-edit', 'mtime-only'] as const)('refuses Save to a file changed elsewhere by %s', async (scenario) => {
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
            await openPhysicalBook(page, name, bytes);
            await addNote(page, note, {
                x: 90,
                y: 100,
            });
            await page.evaluate(
                async ({ fileName, changeBytes, position }) => {
                    sessionStorage.setItem('physical-mtime', '200');
                    if (!changeBytes) {
                        return;
                    }
                    const root = await navigator.storage.getDirectory();
                    const handle = await root.getFileHandle(fileName);
                    const output = await handle.createWritable({ keepExistingData: true });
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
            await expect.poll(() => save.getAttribute('aria-busy'), { timeout: 15_000 }).toBe('false');
            const saved = await readPhysicalBook(page, name);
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
            await page.getByRole('menuitem', { name: /^Save As/u }).click();
            expect(noteTexts(await PDFDocument.load(await readDownloadBytes(await download)))).toContain(note);
        } finally {
            await context.close();
        }
    });
    it('saves an unmodified handle-backed PDF over the same file with Save As without NotReadableError', async () => {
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
                    const file = new File([rawBytes.slice()], fileName, { type: 'application/pdf', lastModified: fileModifiedAt });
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
                        kind: { get: () => 'file', configurable: true },
                        queryPermission: { value: async () => 'granted', configurable: true },
                        requestPermission: { value: async () => 'granted', configurable: true },
                        isSameEntry: {
                            value: async (other: FileSystemHandle) => other.name === fileName,
                            configurable: true,
                        },
                        createWritable: {
                            value: async () => {
                                // Opening a writable stream on the same OS file invalidates earlier File snapshots.
                                generation += 1;
                                const root = await navigator.storage.getDirectory();
                                const opfsWritable = await (await root.getFileHandle(fileName, { create: true })).createWritable();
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
            await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            await page.evaluate(
                async ({ fileName, content }) => {
                    const root = await navigator.storage.getDirectory();
                    const output = await (await root.getFileHandle(fileName, { create: true })).createWritable();
                    await output.write(Uint8Array.from(atob(content), (character) => character.charCodeAt(0)));
                    await output.close();
                },
                { fileName: name, content: book.buffer.toString('base64') },
            );
            await page.getByRole('button', { name: 'Open File', exact: true }).first().click();
            await expect.poll(async () => (await readReadingView(page)).visibleText, { timeout: 30_000 }).toBe('Same file Save As page 1');
            await settleActiveOpen(page);

            await page.getByRole('button', { name: 'Save options', exact: true }).click();
            await page.getByRole('menuitem', { name: /^Save As/u }).click();
            await expect
                .poll(() => page.evaluate(() => (Reflect.get(window, '__getWriteClosedCount') as () => number)()), { timeout: 15_000 })
                .toBe(1);
            await settleActiveOpen(page);
            await expect.poll(async () => (await readReadingView(page)).visibleText, { timeout: 30_000 }).toBe('Same file Save As page 1');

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
