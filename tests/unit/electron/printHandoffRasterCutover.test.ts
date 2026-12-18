import { mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Job } from '@contracts/engine.generated';
import { engineError, type IEngineOptions, type IEngineResult } from '@contracts/engine';

interface IEngineCall {
    job: Job;
    inputs: readonly string[];
    options?: (IEngineOptions & { outputPath?: string | undefined }) | undefined;
}

const state = vi.hoisted(() => ({
    tempRoot: '',
    engineCalls: [] as IEngineCall[],
    engineImpl: null as
        | ((
              job: Job,
              inputs: readonly string[],
              options?: IEngineOptions & { outputPath?: string | undefined },
          ) => Promise<IEngineResult<'image-export', string>>)
        | null,
    printWindowLoadUrlCalls: [] as string[],
    printWindowExecuteJsCalls: 0,
    printWindowPrintCalls: 0,
}));

vi.mock('electron', () => ({
    BrowserWindow: class MockBrowserWindow {
        private destroyed = false;
        readonly webContents = {
            on: () => this.webContents,
            once: () => this.webContents,
            removeListener: () => this.webContents,
            isDestroyed: () => this.destroyed,
            executeJavaScript: async () => {
                state.printWindowExecuteJsCalls += 1;
                return true;
            },
            print: (_options: unknown, callback?: (success: boolean, failureReason: string) => void) => {
                state.printWindowPrintCalls += 1;
                callback?.(true, '');
            },
        };
        async loadURL(url: string) {
            state.printWindowLoadUrlCalls.push(url);
        }
        setTitle() {
            // No-op stub for print window title locking.
        }
        isDestroyed() {
            return this.destroyed;
        }
        close() {
            this.destroyed = true;
        }
        once() {
            return this;
        }
        removeListener() {
            return this;
        }
    },
}));

vi.mock('@electron/utils/appTempDir', () => ({
    getAppTempDir: () => state.tempRoot,
}));

vi.mock('@electron/engine', () => ({
    runDesktopEngine: async (
        job: Job,
        inputs: readonly string[],
        options?: IEngineOptions & { outputPath?: string | undefined },
    ): Promise<IEngineResult<'image-export', string>> => {
        state.engineCalls.push({ job, inputs, options });
        if (state.engineImpl) {
            return state.engineImpl(job, inputs, options);
        }
        const page1 = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0xff, 0xd9]);
        const page2 = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x02, 0x03, 0xff, 0xd9]);
        const outputPath = options?.outputPath ?? join(state.tempRoot, 'default-print.bin');
        await writeFile(outputPath, Buffer.concat([page1, page2]));
        return {
            output: outputPath,
            report: {
                files: [
                    { suffix: '-001', offset: 0, length: page1.byteLength },
                    { suffix: '-002', offset: page1.byteLength, length: page2.byteLength },
                ],
                pageSizes: [
                    { widthPts: 300, heightPts: 400 },
                    { widthPts: 200, heightPts: 400 },
                ],
            },
        };
    },
}));

const { createRasterPrintHtmlPath, openNativePrintDialogForPath } = await import('@electron/utils/printHandoff');

const tempDirs: string[] = [];

async function makeWorkDir() {
    const dir = await mkdtemp(join(tmpdir(), 'print-raster-engine-unit-'));
    tempDirs.push(dir);
    state.tempRoot = dir;
    return dir;
}

function resetState() {
    state.engineCalls = [];
    state.engineImpl = null;
    state.printWindowLoadUrlCalls = [];
    state.printWindowExecuteJsCalls = 0;
    state.printWindowPrintCalls = 0;
}

afterEach(async () => {
    vi.restoreAllMocks();
    resetState();
    while (tempDirs.length > 0) {
        await rm(tempDirs.pop()!, { recursive: true, force: true });
    }
});

describe('createRasterPrintHtmlPath via evb-engine image-export print mode', () => {
    it('runs image-export with print: true, extracts per-page JPEGs, deletes staged stream, and writes CSS page sizes', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'sample.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));

        const result = await createRasterPrintHtmlPath(inputPath, 'Test Print Doc');
        expect(result).not.toBeNull();
        expect(state.engineCalls).toHaveLength(1);
        expect(state.engineCalls[0]?.job).toEqual({
            kind: 'image-export',
            options: {
                source: 'pdf',
                format: 'jpeg',
                desktop: true,
                print: true,
            },
        });
        expect(state.engineCalls[0]?.inputs).toEqual([inputPath]);

        const files = (await readdir(result!.workDir)).sort();
        expect(files.filter((name) => name.endsWith('.ppm'))).toHaveLength(0);
        expect(files.filter((name) => name.endsWith('.bin'))).toHaveLength(0);
        expect(files.filter((name) => name.endsWith('.jpg'))).toEqual(['raster-page-00001.jpg', 'raster-page-00002.jpg']);

        const jpeg1 = await readFile(join(result!.workDir, 'raster-page-00001.jpg'));
        const jpeg2 = await readFile(join(result!.workDir, 'raster-page-00002.jpg'));
        expect(jpeg1.subarray(0, 2)).toEqual(Buffer.from([0xff, 0xd8]));
        expect(jpeg1.subarray(-2)).toEqual(Buffer.from([0xff, 0xd9]));
        expect(jpeg2.byteLength).toBe(15);

        const html = await readFile(result!.htmlPath, 'utf8');
        expect(html).toContain('size: 300.00pt 400.00pt;');
        expect(html).toContain('size: 200.00pt 400.00pt;');
        expect(html).toContain('raster-page-00001.jpg');
        expect(html).toContain('raster-page-00002.jpg');
    });

    it('returns null and cleans scratch when the engine refuses with too-large', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'oversized.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));

        state.engineImpl = async () => {
            throw engineError({ type: 'error', code: 'too-large', message: 'Printable page 1 raster exceeds the print raster limit' });
        };

        expect(await createRasterPrintHtmlPath(inputPath, 'Oversized Print')).toBeNull();
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);
    });

    it('propagates non-refusal engine errors and cleans up scratch', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'corrupt.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));

        state.engineImpl = async () => {
            throw engineError({ type: 'error', code: 'corrupt-xref', message: 'Corrupt PDF xref' });
        };

        await expect(createRasterPrintHtmlPath(inputPath, 'Corrupt Print')).rejects.toMatchObject({
            code: 'corrupt-xref',
            message: 'Corrupt PDF xref',
        });
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);
    });

    it('cancels cleanly before launch and mid-engine run with AbortError and zero leaked scratch dirs', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'cancel.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));

        const preAborted = new AbortController();
        preAborted.abort(new DOMException('Print handoff canceled', 'AbortError'));
        await expect(createRasterPrintHtmlPath(inputPath, 'Pre-Aborted', preAborted.signal)).rejects.toMatchObject({
            name: 'AbortError',
        });
        expect(state.engineCalls).toHaveLength(0);
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);

        const midRun = new AbortController();
        state.engineImpl = async () => {
            midRun.abort(new DOMException('User canceled print', 'AbortError'));
            throw new Error('Document engine stopped');
        };
        await expect(createRasterPrintHtmlPath(inputPath, 'Mid-Run Cancel', midRun.signal)).rejects.toMatchObject({
            name: 'AbortError',
        });
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);
    });

    it('returns a print failure result instead of falling through to native PDF printing when rasterized-html is refused', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'explicit-raster-refusal.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));

        state.engineImpl = async () => {
            throw engineError({ type: 'error', code: 'too-large', message: 'Printable PDF exceeds the 100-page raster limit' });
        };

        const refusal = await openNativePrintDialogForPath(undefined, inputPath, {}, 'WideBanner.pdf', {
            surface: 'rasterized-html',
        });
        expect(refusal).toEqual({
            success: false,
            error: 'Rasterized print surface is unavailable for this document',
        });
        expect(state.printWindowLoadUrlCalls).toEqual([]);
        expect(state.printWindowPrintCalls).toBe(0);
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);
    });

    it('reports canceled: true when openNativePrintDialogForPath is aborted during rasterized-html preparation', async () => {
        const dir = await makeWorkDir();
        const inputPath = join(dir, 'abort-dialog.pdf');
        await writeFile(inputPath, Buffer.from('%PDF-1.4\n%%EOF\n', 'ascii'));

        const controller = new AbortController();
        state.engineImpl = async () => {
            controller.abort(new DOMException('Print handoff canceled', 'AbortError'));
            throw new DOMException('Print handoff canceled', 'AbortError');
        };

        const result = await openNativePrintDialogForPath(undefined, inputPath, {}, 'Abort.pdf', {
            surface: 'rasterized-html',
            signal: controller.signal,
        });
        expect(result).toEqual({
            success: false,
            canceled: true,
            error: 'Print handoff canceled',
        });
        expect(state.printWindowLoadUrlCalls).toEqual([]);
        expect((await readdir(dir)).filter((name) => name.startsWith('pdfExport-'))).toHaveLength(0);
    });
});
