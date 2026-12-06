import {execFileSync} from 'node:child_process';
import {appendFileSync, copyFileSync, openSync, writeFileSync} from 'node:fs';
import {link, mkdtemp, readFile, readdir, rm, stat, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {PDFDocument} from 'pdf-lib';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {requirePageIndex} from '@contracts/pageNumbers';
import type {TDesktopPageOpsRequest} from '@contracts/desktopPdfPageOps';
import {
    BYTES_HEADER,
    FILE_REQUEST_HEADER,
    OPERATION_CODES,
    RESPONSE_JSON,
    RESPONSE_WRITTEN,
    WRITTEN_HEADER,
} from '@contracts/browserPageOpsWasm.generated';
import {createPdfPageOpsWasmRunner, executeDesktopPageOpsRequest, type IPdfPageOpsWasmRunner} from '@node-runtime/pdfPageOpsWasmRunner';
import {createMultiPagePdf, createSparsePdf, runQpdf} from '../pdfPageOpsWasmFixture';
import {loadStagedWasmFixture} from '../stagedWasmFixture';

vi.mock('node:child_process', {spy: true});
vi.mock('node:fs', {spy: true});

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
        const {module} = loadStagedWasmFixture('public/wasm/evb-pdf-page-ops.wasm');
        runner = createPdfPageOpsWasmRunner(module);
    });

    afterEach(async () => {
        runner?.dispose();
        await rm(root, {recursive: true, force: true});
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
        expect(executeDesktopPageOpsRequest(observed, {kind: 'appendAdmission', inputPath})).toEqual({verdict: 'appendable', reason: null});
        const sizes = join(root, 'sizes.jsonl');
        executeDesktopPageOpsRequest(observed, {kind: 'pageSizes', inputPath, outputPath: sizes, metadataOnly: true});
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
                                words: [{text: 'PW09typed', bbox: [10, 10, 100, 30], direction: 'ltr', spaceAfter: false}],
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
            instructions: {pages: [{pageNumber: 1, source}]},
        });
        expect(
            executeDesktopPageOpsRequest(runner, {kind: 'ocrTextVisibility', inputPath: outputPath, pages: [1], withEvbOcrText: true}),
        ).toMatchObject({pages: [expect.objectContaining({pageNumber: 1})]});
        await runQpdf({command: 'check', inputPath: outputPath});

        const original = await readFile(inputPath);
        const save = executeDesktopPageOpsRequest(observed, {
            kind: 'saveMutations',
            mode: 'in-place',
            inputPath,
            outputPath: inputPath,
            appearanceSourcePath: outputPath,
            modifiedAt: 'D:20261001000000Z',
            mutations: {pageRotations: [{pageIndex: requirePageIndex(0), angle: 90}]},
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
        const request = {kind: 'readCatalog', inputPath} as const;
        const malformed: IPdfPageOpsWasmRunner = {...runner, runFileRequest: () => reply};
        expect(() => executeDesktopPageOpsRequest(malformed, request, {maxResponseBytes: 1})).toThrow(
            expect.objectContaining({code: 'too-large'}),
        );
        expect(() => executeDesktopPageOpsRequest(malformed, request, {maxResponseBytes: 2})).toThrow(
            expect.objectContaining({code: 'invalid-request'}),
        );
        expect(executeDesktopPageOpsRequest(runner, request)).toMatchObject({bookmarks: [], pageLabels: []});
    });

    it('rejects conformance facts without the required PDF/A field', () => {
        const incomplete = new TextEncoder().encode(
            JSON.stringify({
                isSigned: false,
                isEncrypted: false,
                isTagged: false,
                hasAcroForm: false,
                hasXfa: false,
                needsRendering: false,
                pdfaMetadataReason: 'absent',
            }),
        );
        const bytes = new Uint8Array(BYTES_HEADER.bytes + incomplete.length);
        const header = new DataView(bytes.buffer);
        header.setUint32(BYTES_HEADER.kind, RESPONSE_JSON, true);
        header.setUint32(BYTES_HEADER.dataLength, incomplete.length, true);
        bytes.set(incomplete, BYTES_HEADER.bytes);
        const malformed = {...runner, runFileRequest: () => bytes};
        expect(() => executeDesktopPageOpsRequest(malformed, {kind: 'conformance', inputPath})).toThrow(
            expect.objectContaining({code: 'invalid-request'}),
        );
    });

    it('refuses a streamed output that hard-links the source', async () => {
        await link(inputPath, outputPath);
        const original = await readFile(inputPath);
        expect(() => executeDesktopPageOpsRequest(runner, {kind: 'pageSizes', inputPath, outputPath})).toThrow(
            expect.objectContaining({code: 'invalid-request'}),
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
                mutations: {pageRotations: [{pageIndex: requirePageIndex(0), angle: 90}]},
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
            process.platform === 'darwin' && childProcess.spawnSync('/bin/df', ['-T', 'apfs', root], {stdio: 'ignore'}).status === 0;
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
                mutations: {pageRotations: [{pageIndex: requirePageIndex(0), angle: 90}]},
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
                const {layer} = JSON.parse(new TextDecoder().decode(frame.subarray(FILE_REQUEST_HEADER.bytes))) as {layer: string};
                layers.push(layer);
                if (layer === 'background') {
                    throw new Error('third layer refused');
                }
                const data = new TextEncoder().encode(JSON.stringify({status: 'extracted', byteLength: 7}));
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
