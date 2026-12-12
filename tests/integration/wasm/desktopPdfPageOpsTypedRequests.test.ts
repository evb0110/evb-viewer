import { execFileSync } from 'node:child_process';
import * as fsModule from 'node:fs';
import { appendFileSync, copyFileSync, existsSync, openSync, utimesSync, writeFileSync } from 'node:fs';
import { link, mkdtemp, open, readFile, readdir, rename, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { PDFDocument, rgb } from 'pdf-lib';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { requirePageIndex } from '@contracts/pageNumbers';
import { shutdownPdfPageOpsWorkers } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { shutdownQpdfWasmWorkers } from '@electron/native-tools/qpdfWasmWorkerClient';
import { installPageOpsQpdfTestLane } from '@tests/helpers/pageOpsQpdfTestLane';
import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import {
    BYTES_HEADER,
    FILE_REQUEST_HEADER,
    OPERATION_CODES,
    RESPONSE_JSON,
    RESPONSE_WRITTEN,
    WRITTEN_HEADER,
} from '@contracts/browserPageOpsWasm.generated';
import type { IDesktopPageOpsAppendExtents, IDesktopPageOpsAppendOutcome } from '@node-runtime/pdfPageOpsHost';
import { createPdfPageOpsWasmRunner, executeDesktopPageOpsRequest, type IPdfPageOpsWasmRunner } from '@node-runtime/pdfPageOpsWasmRunner';
import {
    AppendExtentSink,
    AppendExtentUnsupportedError,
    readExtentWitness,
    type IAppendExtentManifest,
} from '@node-runtime/pdfAppendExtents';
import { createMultiPagePdf, createSparsePdf, runQpdf } from '../pdfPageOpsWasmFixture';
import { loadStagedWasmFixture } from '../stagedWasmFixture';

vi.mock('node:child_process', { spy: true });
vi.mock('node:fs', { spy: true });

let uninstallPageOpsQpdfLane: (() => void) | null = null;

beforeAll(() => {
    uninstallPageOpsQpdfLane = installPageOpsQpdfTestLane();
});

afterAll(async () => {
    await Promise.all([shutdownPdfPageOpsWorkers(), shutdownQpdfWasmWorkers()]);
    uninstallPageOpsQpdfLane?.();
    uninstallPageOpsQpdfLane = null;
});

describe('typed PageOps host requests', () => {
    let root: string;
    let inputPath: string;
    let outputPath: string;
    let runner: IPdfPageOpsWasmRunner;

    beforeEach(async () => {
        root = await mkdtemp(join(tmpdir(), 'typed-page-ops-'));
        inputPath = join(root, 'input.pdf');
        outputPath = join(root, 'output.pdf');
        await createMultiPagePdf(inputPath, 1);
        const { module } = loadStagedWasmFixture('public/wasm/evb-pdf-page-ops.wasm');
        runner = createPdfPageOpsWasmRunner(module);
    });

    afterEach(async () => {
        runner?.dispose();
        await rm(root, { recursive: true, force: true });
    });

    it('renders adjacent tiles from one prepared page and refreshes after same-size file replacement', async () => {
        const tileWasmModule = loadStagedWasmFixture('public/wasm/evb-pdf-tile.wasm').module;
        const makeSource = async (red: boolean) => {
            const doc = await PDFDocument.create();
            const page = doc.addPage([128, 64]);
            page.drawRectangle({ x: 0, y: 0, width: 64, height: 64, color: red ? rgb(1, 0, 0) : rgb(0, 0, 1) });
            return doc.save({ useObjectStreams: false });
        };
        const red = await makeSource(true);
        const blue = await makeSource(false);
        const size = Math.max(red.length, blue.length);
        await writeFile(inputPath, Buffer.concat([red, Buffer.alloc(size - red.length, 32)]));
        await writeFile(outputPath, Buffer.concat([blue, Buffer.alloc(size - blue.length, 32)]));
        const paint = (x: number) => {
            const { pixels } = executeDesktopPageOpsRequest(
                runner,
                {
                    kind: 'decodePageImage',
                    inputPath,
                    request: { pageNumber: 1, width: 64, height: 64, opaque: true, matrix: [1, 0, 0, -1, -x, 64], intent: 'display' },
                },
                { tileWasmModule },
            );
            if (!pixels) {
                throw new Error('Expected an in-memory tile');
            }
            return pixels;
        };
        const reads = vi.spyOn(runner, 'runFileRequest');
        const left = paint(0);
        expect([...left.slice(0, 4)]).toEqual([255, 0, 0, 255]);
        expect([...paint(64).slice(0, 4)]).toEqual([255, 255, 255, 255]);
        expect(reads).toHaveBeenCalledTimes(1);
        await rename(outputPath, inputPath);
        const replaced = paint(0);
        expect([...replaced.slice(0, 4)]).toEqual([0, 0, 255, 255]);
        runner.dispose();
        expect(runner.memoryBytes()).toBe(0);
        expect(paint(0)).toEqual(replaced);
    });

    it('uses the Desktop guest selectors for admission, metadata page sizes, OCR, and appearance-source saves', async () => {
        const selectors: Array<[number, number, number]> = [];
        const observed: IPdfPageOpsWasmRunner = {
            ...runner,
            runFileRequest(frame, io, options) {
                const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
                selectors.push([
                    view.getUint32(FILE_REQUEST_HEADER.operation, true),
                    view.getUint32(FILE_REQUEST_HEADER.afterPage, true),
                    view.getUint32(FILE_REQUEST_HEADER.sourceCount, true),
                ]);
                return runner.runFileRequest(frame, io, options);
            },
        };
        expect(executeDesktopPageOpsRequest(observed, { kind: 'appendAdmission', inputPath })).toEqual({
            verdict: 'appendable',
            reason: null,
        });
        const sizes = join(root, 'sizes.jsonl');
        executeDesktopPageOpsRequest(observed, { kind: 'pageSizes', inputPath, outputPath: sizes, metadataOnly: true });
        expect(JSON.parse((await readFile(sizes, 'utf8')).split('\n')[0]!)).toMatchObject({
            pageCount: 1,
            dominantImageAnalysis: 'unavailable',
        });

        const source = join(root, 'layer.json');
        await writeFile(
            source,
            JSON.stringify({
                rasterWidthPx: 200,
                rasterHeightPx: 200,
                blocks: [
                    {
                        lines: [
                            {
                                bbox: [10, 10, 100, 30],
                                direction: 'ltr',
                                words: [{ text: 'PW09typed', bbox: [10, 10, 100, 30], direction: 'ltr', spaceAfter: false }],
                            },
                        ],
                    },
                ],
            }),
        );
        executeDesktopPageOpsRequest(observed, {
            kind: 'ocrTextLayer',
            inputPath,
            outputPath,
            instructions: { pages: [{ pageNumber: 1, source }] },
        });
        expect(
            executeDesktopPageOpsRequest(runner, { kind: 'ocrTextVisibility', inputPath: outputPath, pages: [1], withEvbOcrText: true }),
        ).toMatchObject({ pages: [expect.objectContaining({ pageNumber: 1 })] });
        await runQpdf({ command: 'check', inputPath: outputPath });

        const original = await readFile(inputPath);
        const save = executeDesktopPageOpsRequest(observed, {
            kind: 'saveMutations',
            mode: 'in-place',
            inputPath,
            outputPath: inputPath,
            appearanceSourcePath: outputPath,
            modifiedAt: 'D:20261001000000Z',
            mutations: { pageRotations: [{ pageIndex: requirePageIndex(0), angle: 90 }] },
        });
        expect(save.report).toBeDefined();
        const appended = await readFile(inputPath);
        expect(appended.subarray(0, original.length)).toEqual(original);
        expect(appended.length).toBeGreaterThan(original.length);
        expect((await PDFDocument.load(appended)).getPage(0).getRotation().angle).toBe(90);
        expect(selectors).toEqual([
            [OPERATION_CODES.appendAdmission, 1, 1],
            [OPERATION_CODES.readPageSizesSidecar, 1, 1],
            [OPERATION_CODES.ocrTextLayer, 1, 2],
            [OPERATION_CODES.saveMutationsReported, 1, 2],
        ]);
    });

    it('checks the byte cap before UTF-8 decode and succeeds on a fresh request', () => {
        const invalidBytes = Uint8Array.of(0xff, 0xff);
        const reply = new Uint8Array(BYTES_HEADER.bytes + invalidBytes.length);
        const view = new DataView(reply.buffer);
        view.setUint32(BYTES_HEADER.kind, RESPONSE_JSON, true);
        view.setUint32(BYTES_HEADER.dataLength, invalidBytes.length, true);
        reply.set(invalidBytes, BYTES_HEADER.bytes);
        const request = { kind: 'readCatalog', inputPath } as const;
        const malformed: IPdfPageOpsWasmRunner = { ...runner, runFileRequest: () => reply };
        expect(() => executeDesktopPageOpsRequest(malformed, request, { maxResponseBytes: 1 })).toThrow(
            expect.objectContaining({ code: 'too-large' }),
        );
        expect(() => executeDesktopPageOpsRequest(malformed, request, { maxResponseBytes: 2 })).toThrow(
            expect.objectContaining({ code: 'invalid-request' }),
        );
        expect(executeDesktopPageOpsRequest(runner, request)).toMatchObject({ bookmarks: [], pageLabels: [] });
    });

    it.each([2, 4, 10])('appends and reads a revision beyond %i GiB through wasm32', async (gib) => {
        const boundary = gib * 1024 ** 3;
        const length = await createSparsePdf(inputPath, boundary + 64 * 1024);
        expect(length).toBeGreaterThan(boundary);
        expect(executeDesktopPageOpsRequest(runner, { kind: 'appendAdmission', inputPath })).toMatchObject({
            verdict: 'unverified',
            reason: expect.stringContaining('verified through indexed reader'),
        });
        const title = `Bookmark beyond ${gib} GiB`;
        const reply = executeDesktopPageOpsRequest(runner, {
            kind: 'saveMutations',
            inputPath,
            outputPath: inputPath,
            mode: 'in-place',
            modifiedAt: 'D:20261001000000Z',
            mutations: {
                bookmarks: {
                    totalPages: 1,
                    untitledLabel: 'Untitled',
                    items: [
                        {
                            title,
                            pageIndex: requirePageIndex(0),
                            pageYRatio: 0.5,
                            namedDest: null,
                            bold: false,
                            italic: false,
                            color: null,
                            items: [],
                        },
                    ],
                },
            },
        });
        expect(reply.report).toBeDefined();
        const appended = (await stat(inputPath)).size - length;
        expect(appended).toBeGreaterThan(0);
        expect(appended).toBeLessThan(64 * 1024);
        const file = await open(inputPath, 'r');
        try {
            const tail = Buffer.alloc(appended);
            expect((await file.read(tail, 0, appended, length)).bytesRead).toBe(appended);
            expect(tail.toString('latin1')).toMatch(gib === 10 ? /\/Type\s*\/XRef/u : /\nxref\b/u);
        } finally {
            await file.close();
        }
        expect(executeDesktopPageOpsRequest(runner, { kind: 'readCatalog', inputPath })).toMatchObject({
            bookmarks: [expect.objectContaining({ title })],
        });
        await expect(runQpdf({ command: 'check', inputPath })).resolves.toMatchObject({ exitCode: 0 });
    });

    it('rejects conformance facts without the required PDF/A field', () => {
        const incomplete = new TextEncoder().encode(
            JSON.stringify({
                isSigned: false,
                isEncrypted: false,
                isTagged: false,
                hasAcroForm: false,
                hasXfa: false,
                hasAcroFormFields: false,
                needsRendering: false,
                pdfaMetadataReason: 'absent',
            }),
        );
        const bytes = new Uint8Array(BYTES_HEADER.bytes + incomplete.length);
        const header = new DataView(bytes.buffer);
        header.setUint32(BYTES_HEADER.kind, RESPONSE_JSON, true);
        header.setUint32(BYTES_HEADER.dataLength, incomplete.length, true);
        bytes.set(incomplete, BYTES_HEADER.bytes);
        const malformed = { ...runner, runFileRequest: () => bytes };
        expect(() => executeDesktopPageOpsRequest(malformed, { kind: 'conformance', inputPath })).toThrow(
            expect.objectContaining({ code: 'invalid-request' }),
        );
    });

    it('refuses a streamed output that hard-links the source', async () => {
        await link(inputPath, outputPath);
        const original = await readFile(inputPath);
        expect(() => executeDesktopPageOpsRequest(runner, { kind: 'pageSizes', inputPath, outputPath })).toThrow(
            expect.objectContaining({ code: 'invalid-request' }),
        );
        await expect(readFile(inputPath)).resolves.toEqual(original);
        await expect(readFile(outputPath)).resolves.toEqual(original);
    });

    it('discards staged append if the source witness changes before publication', async () => {
        await writeFile(outputPath, 'existing destination');
        const changed: IPdfPageOpsWasmRunner = {
            ...runner,
            runFileRequest(frame, io, options) {
                const result = runner.runFileRequest(frame, io, options);
                appendFileSync(inputPath, '\n% source changed during the write\n');
                return result;
            },
        };
        expect(() =>
            executeDesktopPageOpsRequest(changed, {
                kind: 'saveMutations',
                mode: 'staged',
                inputPath,
                outputPath,
                modifiedAt: 'D:20261001000000Z',
                mutations: { pageRotations: [{ pageIndex: requirePageIndex(0), angle: 90 }] },
            }),
        ).toThrow(/Input PDF.*changed/u);
        await expect(readFile(outputPath, 'utf8')).resolves.toBe('existing destination');
        expect((await readdir(root)).sort()).toEqual(['input.pdf', 'output.pdf']);
    });

    it.each([false, true])('preserves sparse blocks on staged append (forced copy fallback: %s)', async (forceFallback) => {
        const sourceLength = await createSparsePdf(inputPath, 32 * 1024 * 1024);
        const exec = vi.mocked(execFileSync);
        const copy = vi.mocked(copyFileSync);
        const childProcess = await vi.importActual<typeof import('node:child_process')>('node:child_process');
        const apfs =
            process.platform === 'darwin' && childProcess.spawnSync('/bin/df', ['-T', 'apfs', root], { stdio: 'ignore' }).status === 0;
        if (forceFallback && process.platform === 'darwin') {
            exec.mockImplementation((command, ...args) => {
                if (command === '/bin/cp') {
                    throw new Error('clone unavailable');
                }
                return Reflect.apply(childProcess.execFileSync, undefined, [command, ...args]);
            });
        } else if (forceFallback) {
            copy.mockImplementationOnce(() => {
                throw new Error('reflink unavailable');
            });
        }
        try {
            exec.mockClear();
            copy.mockClear();
            const reply = executeDesktopPageOpsRequest(runner, {
                kind: 'saveMutations',
                inputPath,
                outputPath,
                mode: 'staged',
                modifiedAt: 'D:20261001000000Z',
                mutations: { pageRotations: [{ pageIndex: requirePageIndex(0), angle: 90 }] },
            });
            expect(reply.report).toBeDefined();
            expect((await stat(inputPath)).size).toBe(sourceLength);
            const output = await stat(outputPath);
            expect(output.size).toBeGreaterThan(sourceLength);
            if (process.platform !== 'win32') {
                expect(output.blocks * 512).toBeLessThan(sourceLength / 4);
            }
            if (apfs) {
                const index = exec.mock.calls.findIndex(([path]) => path === '/bin/cp');
                expect(index).toBeGreaterThanOrEqual(0);
                expect(exec.mock.results[index]?.type).toBe(forceFallback ? 'throw' : 'return');
            } else if (forceFallback && process.platform !== 'darwin') {
                expect(copy).toHaveBeenCalledOnce();
            }
            expect((await readdir(root)).sort()).toEqual(['input.pdf', 'output.pdf']);
        } finally {
            exec.mockRestore();
            copy.mockRestore();
        }
    });

    it('rolls back an incomplete tuple and preserves all existing destinations', async () => {
        const backgroundOutputPath = join(root, 'bg.png');
        const foregroundOutputPath = join(root, 'fg.jp2');
        const selectionMaskOutputPath = join(root, 'mask.png');
        const targets = [backgroundOutputPath, foregroundOutputPath, selectionMaskOutputPath];
        await Promise.all(targets.map((path) => writeFile(path, 'existing layer')));
        const layers: string[] = [];
        const failing: IPdfPageOpsWasmRunner = {
            ...runner,
            runFileRequest(frame, io) {
                const sink = io.sink;
                if (sink === null) {
                    return new Uint8Array();
                }
                const { layer } = JSON.parse(new TextDecoder().decode(frame.subarray(FILE_REQUEST_HEADER.bytes))) as { layer: string };
                layers.push(layer);
                if (layer === 'background') {
                    throw new Error('third layer refused');
                }
                const data = new TextEncoder().encode(JSON.stringify({ status: 'extracted', byteLength: 7 }));
                const reply = new Uint8Array(WRITTEN_HEADER.bytes + data.length);
                const header = new DataView(reply.buffer);
                header.setUint32(WRITTEN_HEADER.kind, RESPONSE_WRITTEN, true);
                header.setFloat64(WRITTEN_HEADER.length, 7, true);
                reply.set(data, WRITTEN_HEADER.bytes);

                sink.fd = openSync(sink.path, 'wx', 0o600);
                writeFileSync(sink.fd, 'partial');
                sink.createdBySink = true;
                sink.writtenAny = true;
                return reply;
            },
        };
        const request: TDesktopPageOpsRequest<'extractMrcDecodedTuple'> = {
            kind: 'extractMrcDecodedTuple',
            inputPath,
            pageNumber: 1,
            backgroundOutputPath,
            foregroundOutputPath,
            selectionMaskOutputPath,
        };
        expect(() => executeDesktopPageOpsRequest(failing, request)).toThrow('third layer refused');
        expect(layers).toEqual(['selectionMask', 'foreground', 'background']);
        for (const target of targets) {
            await expect(readFile(target, 'utf8')).resolves.toBe('existing layer');
        }
        expect((await readdir(root)).sort()).toEqual(['bg.png', 'fg.jp2', 'input.pdf', 'mask.png']);
    });
});

describe('Optimize append extents on the real PageOps guest', () => {
    const PHOTO_FIXTURE = 'tests/fixtures/optimize-typeset-photo.pdf';
    let root: string;
    let inputPath: string;
    let runner: IPdfPageOpsWasmRunner;

    beforeEach(async () => {
        root = await mkdtemp(join(tmpdir(), 'page-ops-append-extents-'));
        inputPath = join(root, 'input.pdf');
        // Two pages with their own copy of one photo, so each recompress pass can append a revision.
        const photo = await PDFDocument.load(await readFile(PHOTO_FIXTURE));
        const document = await PDFDocument.create();
        for (const _page of [1, 2]) {
            const [page] = await document.copyPages(photo, [0]);
            document.addPage(page!);
        }
        await writeFile(inputPath, await document.save());
        const { module } = loadStagedWasmFixture('public/wasm/evb-pdf-page-ops.wasm');
        runner = createPdfPageOpsWasmRunner(module);
    });

    afterEach(async () => {
        vi.mocked(fsModule.writeSync).mockRestore();
        vi.restoreAllMocks();
        runner?.dispose();
        await rm(root, { recursive: true, force: true });
    });

    function recompress(input: string, output: string, skipPages: number[], appendExtents?: IDesktopPageOpsAppendExtents) {
        const outcome: IDesktopPageOpsAppendOutcome = { sealed: null };
        const reply = executeDesktopPageOpsRequest(
            runner,
            {
                kind: 'recompressImages',
                inputPath: input,
                outputPath: output,
                instructions: { targetDpi: 150, quality: 60, maxByteRatio: 0.9, skipPages },
            },
            appendExtents === undefined ? {} : { appendExtents },
            outcome,
        );
        return { reply, sealed: outcome.sealed };
    }

    function chainOf(...paths: string[]): IAppendExtentManifest {
        return { segments: paths.map((path) => ({ path, witness: readExtentWitness(path) })) };
    }

    /** Each appended revision draws a fresh random trailer `/ID`; mask its hex digits so equal bytes compare equal. */
    function withoutRevisionIds(bytes: Buffer) {
        return bytes
            .toString('latin1')
            .replace(/\/ID\s*\[\s*<([0-9A-Fa-f]*)>\s*<([0-9A-Fa-f]*)>\s*\]/gu, (match) =>
                match.replace(/[0-9A-Fa-f](?=[0-9A-Fa-f]*>)/gu, '0'),
            );
    }

    async function concat(...paths: string[]) {
        return withoutRevisionIds(Buffer.concat(await Promise.all(paths.map((path) => readFile(path)))));
    }

    async function bytesOf(path: string) {
        return withoutRevisionIds(await readFile(path));
    }

    it('seals one tail per pass whose chain holds the bytes of the ordinary full-copy outputs', async () => {
        const control1 = recompress(inputPath, join(root, 'control-1.pdf'), [2]);
        const control2 = recompress(join(root, 'control-1.pdf'), join(root, 'control-2.pdf'), [1]);
        expect(control1.reply.written && control2.reply.written).toBe(true);

        const first = recompress(inputPath, join(root, 'pilot-1.pdf'), [2], {
            input: chainOf(inputPath),
            allowTail: true,
            simulateCloneMiss: true,
        });
        expect(first.reply).toEqual(control1.reply);
        expect(first.sealed).not.toBeNull();
        expect(existsSync(join(root, 'pilot-1.pdf'))).toBe(false);
        const tail1 = first.sealed!.path;
        expect((await stat(tail1)).size).toBeLessThan((await stat(inputPath)).size / 2);
        expect(await concat(inputPath, tail1)).toEqual(await bytesOf(join(root, 'control-1.pdf')));

        const chain: IAppendExtentManifest = { segments: [...chainOf(inputPath).segments, first.sealed!] };
        const second = recompress(inputPath, join(root, 'pilot-2.pdf'), [1], { input: chain, allowTail: true, simulateCloneMiss: true });
        expect(second.reply).toEqual(control2.reply);
        expect(await concat(inputPath, tail1, second.sealed!.path)).toEqual(await bytesOf(join(root, 'control-2.pdf')));
        expect((await readdir(root)).filter((name) => name.includes('pilot'))).toEqual(
            [basename(tail1), basename(second.sealed!.path)].sort(),
        );

        // An already-recompressed input changes nothing: no tail and no output.
        const noop = recompress(inputPath, join(root, 'noop.pdf'), [], {
            input: { segments: [...chain.segments, second.sealed!] },
            allowTail: true,
            simulateCloneMiss: true,
        });
        expect(noop).toMatchObject({ reply: { written: false }, sealed: null });
        expect((await readdir(root)).some((name) => name.includes('noop'))).toBe(false);
    });

    it('keeps the native clone route, or stages a tail on a filesystem without reflinks, with the same bytes', async () => {
        recompress(inputPath, join(root, 'control.pdf'), [2]);
        const native = recompress(inputPath, join(root, 'native.pdf'), [2], { input: chainOf(inputPath), allowTail: true });
        const expected = await bytesOf(join(root, 'control.pdf'));
        if (native.sealed === null) {
            expect(await bytesOf(join(root, 'native.pdf'))).toEqual(expected);
        } else {
            expect(process.platform).toBe('linux');
            expect(await concat(inputPath, native.sealed.path)).toEqual(expected);
        }
    });

    it('replays the whole pass once on the ordinary path after an unsupported write removes its tail', async () => {
        recompress(inputPath, join(root, 'control-1.pdf'), [2]);
        recompress(join(root, 'control-1.pdf'), join(root, 'control-2.pdf'), [1]);
        const first = recompress(inputPath, join(root, 'pilot-1.pdf'), [2], {
            input: chainOf(inputPath),
            allowTail: true,
            simulateCloneMiss: true,
        });
        const chain: IAppendExtentManifest = { segments: [...chainOf(inputPath).segments, first.sealed!] };

        const write = AppendExtentSink.prototype.write;
        const abandoned: string[] = [];
        vi.spyOn(AppendExtentSink.prototype, 'write').mockImplementationOnce(function (this: AppendExtentSink, view, at) {
            write.call(this, view, at);
            abandoned.push(this.tailPath);
            throw new AppendExtentUnsupportedError('injected unsupported sink shape');
        });
        // The composite input has no single file to clone, so the replay streams the chain into one full output.
        const replayed = recompress(inputPath, join(root, 'pilot-2.pdf'), [1], { input: chain, allowTail: true, simulateCloneMiss: true });
        expect(abandoned).toHaveLength(1);
        expect(existsSync(abandoned[0]!)).toBe(false);
        expect(replayed).toMatchObject({ reply: { written: true }, sealed: null });
        expect(await bytesOf(join(root, 'pilot-2.pdf'))).toEqual(await bytesOf(join(root, 'control-2.pdf')));
    });

    it('completes a progressing short tail write and fails a full disk without replay or leftovers', async () => {
        recompress(inputPath, join(root, 'control.pdf'), [2]);
        const expected = await bytesOf(join(root, 'control.pdf'));
        const writeSync = vi.mocked(fsModule.writeSync);
        const real = (await vi.importActual<typeof import('node:fs')>('node:fs')).writeSync;
        writeSync.mockImplementationOnce(((fd: number, buffer: Uint8Array, offset: number, length: number, position: number) =>
            real(fd, buffer, offset, Math.min(length, 7), position)) as typeof fsModule.writeSync);
        const short = recompress(inputPath, join(root, 'short.pdf'), [2], {
            input: chainOf(inputPath),
            allowTail: true,
            simulateCloneMiss: true,
        });
        expect(await concat(inputPath, short.sealed!.path)).toEqual(expected);
        await rm(short.sealed!.path);

        writeSync.mockImplementationOnce((() => {
            throw Object.assign(new Error('ENOSPC: no space left on device'), { code: 'ENOSPC' });
        }) as typeof fsModule.writeSync);
        expect(() =>
            recompress(inputPath, join(root, 'full.pdf'), [2], { input: chainOf(inputPath), allowTail: true, simulateCloneMiss: true }),
        ).toThrow(expect.objectContaining({ code: 'io' }));
        expect((await readdir(root)).sort()).toEqual(['control.pdf', 'input.pdf']);

        const healthy = recompress(inputPath, join(root, 'healthy.pdf'), [2], {
            input: chainOf(inputPath),
            allowTail: true,
            simulateCloneMiss: true,
        });
        expect(await concat(inputPath, healthy.sealed!.path)).toEqual(expected);
    });

    it('refuses an input rewritten in place with its mtime restored', async () => {
        const seconds = 1_700_000_000;
        utimesSync(inputPath, seconds, seconds);
        const chain = chainOf(inputPath);
        const changed = await readFile(inputPath);
        changed[0] = 0;
        writeFileSync(inputPath, changed);
        utimesSync(inputPath, seconds, seconds);
        expect(() =>
            recompress(inputPath, join(root, 'drift.pdf'), [2], { input: chain, allowTail: true, simulateCloneMiss: true }),
        ).toThrow('changed on disk');
        expect((await readdir(root)).sort()).toEqual(['input.pdf']);
    });
});
