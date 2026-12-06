import {execFileSync, spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {closeSync, ftruncateSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync, writeSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {createCanvas} from '@napi-rs/canvas';
import {PDFDocument} from 'pdf-lib';
import {afterAll, afterEach, beforeAll, describe, expect, it, vi} from 'vitest';
import type {INativeWasmTool} from '@app/platform/browser/nativeWasmTool';
import {encodeMultiPageTiffHeader} from '@pdf-core/tiffEncoding';
import {PDF_IMAGE_COMBINE_HOST_IMPORT_NAMES, PDF_IMAGE_COMBINE_HOST_STATUS} from '@contracts/pdfImageCombineHostAbi';
import {createPdfImageCombineHostWasmRunner, loadPdfImageCombineHostWasmModule} from '@node-runtime/pdfImageCombineHostWasmRunner';
import {
    SparseBlob,
    SparseSyncAccessHandle,
    stubFileReaderSync,
    stubOriginPrivateFileSystem,
    SyncReadableBlob,
    type IStoreFile,
} from '@tests/helpers/browserStoreFakes';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';

const MiB = 1024 * 1024;
const FOUR_GIB = 4 * 1024 * MiB;
const HOST_WASM_PATH = join(process.cwd(), 'public/wasm/evb-pdf-image-combine-host.wasm');
const ZERO_IMPORT_WASM_PATH = join(process.cwd(), 'public/wasm/evb-pdf-image-combine.wasm');

let hostWasm: Uint8Array<ArrayBuffer>;
let zeroImportWasm: Uint8Array<ArrayBuffer>;
let workDir: string;

beforeAll(() => {
    hostWasm = new Uint8Array(readFileSync(HOST_WASM_PATH));
    zeroImportWasm = new Uint8Array(readFileSync(ZERO_IMPORT_WASM_PATH));
    workDir = mkdtempSync(join(process.env.TMPDIR ?? tmpdir(), 'evb-host-combine-'));
});

afterAll(() => {
    rmSync(workDir, {recursive: true, force: true});
});

afterEach(() => {
    vi.unstubAllGlobals();
});

const latin1 = (bytes: Uint8Array) => Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString('latin1');
const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

/** A JPEG whose EXIF orientation is `orientation`, as a camera writes one. */
function createJpeg(width: number, height: number, color: string, orientation = 1) {
    const canvas = createCanvas(width, height);
    const context = canvas.getContext('2d');
    context.fillStyle = color;
    context.fillRect(0, 0, width, height);
    const jpeg = canvas.toBuffer('image/jpeg');
    const exif = Buffer.from([
        0xff,
        0xe1,
        0x00,
        0x22,
        0x45,
        0x78,
        0x69,
        0x66,
        0x00,
        0x00,
        0x49,
        0x49,
        0x2a,
        0x00,
        0x08,
        0x00,
        0x00,
        0x00,
        0x01,
        0x00,
        0x12,
        0x01,
        0x03,
        0x00,
        0x01,
        0x00,
        0x00,
        0x00,
        orientation,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
    ]);
    return new Uint8Array(Buffer.concat([jpeg.subarray(0, 2), exif, jpeg.subarray(2)]));
}

function createPng(width: number, height: number, color: string) {
    const canvas = createCanvas(width, height);
    const context = canvas.getContext('2d');
    context.fillStyle = color;
    context.fillRect(0, 0, width, height);
    return new Uint8Array(canvas.toBuffer('image/png'));
}

function createTwoFrameTiff() {
    const frames = [
        {width: 140, height: 100, rgba: [40, 120, 210, 255]},
        {width: 100, height: 100, rgba: [30, 160, 80, 255]},
    ];
    const payloads = frames.map(({width, height, rgba}) => {
        const bytes = new Uint8Array(width * height * 4);
        for (let offset = 0; offset < bytes.length; offset += 4) {
            bytes.set(rgba, offset);
        }
        return bytes;
    });
    const {header, firstDataOffset, totalByteLength} = encodeMultiPageTiffHeader(
        frames.map((frame, index) => ({
            width: frame.width,
            height: frame.height,
            dataLength: payloads[index]!.byteLength,
            dpiX: 72,
            dpiY: 72,
        })),
    );
    const tiff = new Uint8Array(totalByteLength);
    tiff.set(header, 0);
    let offset = firstDataOffset;
    for (const payload of payloads) {
        tiff.set(payload, offset);
        offset += payload.byteLength;
    }
    return tiff;
}

function effectivePageSizes(pdf: PDFDocument) {
    return pdf.getPages().map((page) => {
        const {width, height} = page.getSize();
        const rotation = ((page.getRotation().angle % 360) + 360) % 360;
        return rotation === 90 || rotation === 270 ? {width: height, height: width} : {width, height};
    });
}

/** Writes the sparse file a handle holds to disk, as sparse, for readers that open files. */
function materializeSparse(handle: SparseSyncAccessHandle, name: string) {
    const path = join(workDir, name);
    const fd = openSync(path, 'w+');
    try {
        ftruncateSync(fd, handle.size);
        for (const chunk of handle.chunks) {
            writeSync(fd, chunk.bytes, 0, chunk.bytes.byteLength, chunk.at);
        }
    } finally {
        closeSync(fd);
    }
    return path;
}

function hasBinary(command: string) {
    const result = spawnSync(command, ['--version'], {stdio: 'ignore'});
    return result.error === undefined && result.status === 0;
}

/** Checks a PDF with qpdf (where installed) and Poppler's pdfinfo, which read it independently of this engine. */
function checkWithIndependentReaders(path: string, pageCount: number) {
    if (hasBinary('qpdf')) {
        const check = spawnSync('qpdf', ['--check', path], {encoding: 'utf8'});
        expect(check.status, check.stderr + check.stdout).toBe(0);
    }
    const info = execFileSync(resolveExternalPdfOracle('pdfinfo'), [path], {encoding: 'utf8'});
    expect(info).toMatch(new RegExp(`Pages:\\s+${pageCount}\\b`, 'u'));
    return info;
}

describe('browser evb_host imports', () => {
    const {io, tooLarge, invalidRequest, cancelled} = PDF_IMAGE_COMBINE_HOST_STATUS;

    type THost = Record<(typeof PDF_IMAGE_COMBINE_HOST_IMPORT_NAMES)[number], (...args: number[]) => number>;

    /**
     * Runs `script` as the engine would, through `callImageCombineHost`: the script calls the host imports on
     * linear memory and returns the engine's result code and output.
     */
    async function runScripted(
        session: Parameters<typeof import('@app/platform/browser-api/browserPdfImageCombineHost').callImageCombineHost>[2],
        script: (host: THost, memory: WebAssembly.Memory) => {code: number; output?: Uint8Array; error?: string},
    ) {
        vi.resetModules();
        const module = await import('@app/platform/browser-api/browserPdfImageCombineHost');
        // Room for one bounded 8 MiB read at 64 KiB.
        const memory = new WebAssembly.Memory({initial: 160});
        const host = module.createImageCombineHostImports(() => memory).evb_host as THost;
        const RESULT = 3 * 65536;
        let outputLength = 0;
        let errorLength = 0;
        const tool: INativeWasmTool = {
            memory,
            alloc: () => 65536,
            free: () => {},
            run: () => {
                const result = script(host, memory);
                const bytes = result.output ?? new TextEncoder().encode(result.error ?? '');
                new Uint8Array(memory.buffer, RESULT, bytes.byteLength).set(bytes);
                outputLength = result.output ? bytes.byteLength : 0;
                errorLength = result.output ? 0 : bytes.byteLength;
                return result.code;
            },
            outputPtr: () => RESULT,
            outputLen: () => outputLength,
            errorPtr: () => RESULT,
            errorLen: () => errorLength,
        };
        return module.callImageCombineHost(tool, {operation: {kind: 'pdf-session-abort'}}, session);
    }

    const lastError = (host: THost, memory: WebAssembly.Memory, maxLength = 1024) => {
        const length = host.evb_host_last_error(8, maxLength);
        return new TextDecoder().decode(new Uint8Array(memory.buffer, 8, length));
    };
    const reader = {readAsArrayBuffer: (blob: Blob) => (blob as SyncReadableBlob | SparseBlob).read().buffer as ArrayBuffer};

    it('opens, measures, reads by bounded range past 4 GiB, and closes inputs, refusing bad handles and ranges', async () => {
        const far = FOUR_GIB + 5;
        const sparse = new SparseBlob(FOUR_GIB + 64, [{at: far, bytes: new TextEncoder().encode('past-4-gib')}]);
        const small = new SyncReadableBlob(new TextEncoder().encode('small input'));
        const seen: Record<string, unknown> = {};
        const result = await runScripted({sources: [sparse, small], reader, maxInputBytes: null}, (host, memory) => {
            const handle = host.evb_host_input_open(0);
            seen.handle = handle;
            seen.length = host.evb_host_input_len(handle);
            seen.read = host.evb_host_input_read(handle, far, 1024, 10);
            seen.bytes = new TextDecoder().decode(new Uint8Array(memory.buffer, 1024, 10));
            // One call copies at most 8 MiB: the engine asks again for the rest.
            seen.bounded = host.evb_host_input_read(handle, 0, 65536, 12 * MiB);
            seen.pastEnd = host.evb_host_input_read(handle, FOUR_GIB + 64, 1024, 16);
            seen.negative = host.evb_host_input_read(handle, -1, 1024, 16);
            seen.negativeError = lastError(host, memory);
            seen.badHandle = host.evb_host_input_read(99, 0, 1024, 16);
            seen.badHandleError = lastError(host, memory);
            seen.badIndex = host.evb_host_input_open(2);
            seen.badLength = host.evb_host_input_len(99);
            seen.close = host.evb_host_input_close(handle);
            seen.afterClose = host.evb_host_input_read(handle, 0, 1024, 4);
            const second = host.evb_host_input_open(1);
            seen.small = host.evb_host_input_read(second, 6, 2048, 64);
            seen.smallBytes = new TextDecoder().decode(new Uint8Array(memory.buffer, 2048, 5));
            return {code: 0, output: new TextEncoder().encode('{}')};
        });
        expect(result.status).toBe('succeeded');
        expect(seen).toMatchObject({
            handle: 1,
            length: FOUR_GIB + 64,
            read: 10,
            bytes: 'past-4-gib',
            bounded: 8 * MiB,
            pastEnd: 0,
            negative: invalidRequest,
            negativeError: 'Invalid host input read range: offset=-1, len=16',
            badHandle: invalidRequest,
            badHandleError: 'Invalid host input handle: 99',
            badIndex: invalidRequest,
            badLength: -1,
            close: 0,
            afterClose: invalidRequest,
            small: 5,
            smallBytes: 'input',
        });
    });

    it('shares eight read blocks across input handles and copies across block boundaries', async () => {
        const block = 256 * 1024;
        const source = new SparseBlob(9 * block, [{at: block - 1, bytes: Uint8Array.of(41, 42)}]);
        const other = new SyncReadableBlob(Uint8Array.of(43));
        const readAsArrayBuffer = vi.fn(reader.readAsArrayBuffer);
        await runScripted({sources: [source, other, source], reader: {readAsArrayBuffer}}, (host, memory) => {
            const first = host.evb_host_input_open(0);
            expect(host.evb_host_input_read(first, block - 1, 1024, 2)).toBe(2);
            expect([...new Uint8Array(memory.buffer, 1024, 2)]).toEqual([41, 42]);
            expect(host.evb_host_input_close(first)).toBe(0);
            const reopened = host.evb_host_input_open(2);
            expect(host.evb_host_input_read(reopened, block - 1, 1024, 1)).toBe(1);
            for (let index = 2; index < 8; index += 1) {
                expect(host.evb_host_input_read(reopened, index * block, 1024, 1)).toBe(1);
            }
            expect(readAsArrayBuffer).toHaveBeenCalledTimes(8);

            const second = host.evb_host_input_open(1);
            expect(host.evb_host_input_read(second, 0, 1024, 2)).toBe(1);
            expect(new Uint8Array(memory.buffer)[1024]).toBe(43);
            expect(host.evb_host_input_read(reopened, block - 1, 1024, 1)).toBe(1);
            expect(readAsArrayBuffer).toHaveBeenCalledTimes(9);
            expect(host.evb_host_input_read(reopened, block, 1024, 1)).toBe(1);
            expect(readAsArrayBuffer).toHaveBeenCalledTimes(10);
            expect(readAsArrayBuffer.mock.calls.map(([slice]) => slice.size)).toEqual([...Array<number>(8).fill(block), 1, block]);
            return {code: 0, output: new TextEncoder().encode('{}')};
        });
    });

    it('reports a short host read as I/O and rereads the block on the next attempt', async () => {
        const source = new SyncReadableBlob(Uint8Array.of(41, 42));
        const readAsArrayBuffer = vi.fn(reader.readAsArrayBuffer).mockReturnValueOnce(new ArrayBuffer(1));
        await runScripted({sources: [source], reader: {readAsArrayBuffer}}, (host, memory) => {
            const handle = host.evb_host_input_open(0);
            expect(host.evb_host_input_read(handle, 0, 1024, 2)).toBe(io);
            expect(lastError(host, memory)).toBe('Input 1 ended at 1 bytes, not 2');
            expect(host.evb_host_input_read(handle, 0, 1024, 2)).toBe(2);
            expect([...new Uint8Array(memory.buffer, 1024, 2)]).toEqual([41, 42]);
            return {code: 0, output: new TextEncoder().encode('{}')};
        });
        expect(readAsArrayBuffer).toHaveBeenCalledTimes(2);
    });

    it('caps open inputs and input size as desktop does', async () => {
        const blob = new SyncReadableBlob(new Uint8Array(16));
        const seen: number[] = [];
        let message = '';
        await runScripted({sources: Array.from({length: 40}, () => blob), reader, maxInputBytes: 8}, (host, memory) => {
            seen.push(host.evb_host_input_open(0));
            message = lastError(host, memory);
            return {code: 0, output: new TextEncoder().encode('{}')};
        });
        expect(seen).toEqual([tooLarge]);
        expect(message).toBe('Input 0 is too large to combine safely: 16 bytes');

        const opened: number[] = [];
        await runScripted({sources: Array.from({length: 40}, () => blob), reader}, (host) => {
            for (let index = 0; index < 33; index += 1) {
                opened.push(host.evb_host_input_open(index));
            }
            return {code: 0, output: new TextEncoder().encode('{}')};
        });
        expect(opened.slice(0, 32)).toEqual(Array.from({length: 32}, (_, index) => index + 1));
        expect(opened[32]).toBe(tooLarge);
    });

    it('writes and zero-fills the output past 4 GiB, extending by truncation rather than writing zeros', async () => {
        const sink = new SparseSyncAccessHandle();
        const result = await runScripted({sources: [], reader, sink}, (host, memory) => {
            new Uint8Array(memory.buffer, 1024, 4).set(new TextEncoder().encode('head'));
            expect(host.evb_host_sink_write(0, 1024, 4)).toBe(0);
            expect(host.evb_host_sink_zero_fill(4, FOUR_GIB)).toBe(0);
            new Uint8Array(memory.buffer, 1024, 4).set(new TextEncoder().encode('tail'));
            expect(host.evb_host_sink_write(FOUR_GIB + 4, 1024, 4)).toBe(0);
            // A gap inside what is written is cleared with zeros.
            expect(host.evb_host_sink_zero_fill(1, 2)).toBe(0);
            expect(host.evb_host_sink_write(0, 1024, 0)).toBe(0);
            expect(host.evb_host_sink_write(Number.MAX_SAFE_INTEGER, 1024, 4)).toBe(tooLarge);
            expect(host.evb_host_sink_zero_fill(-1, 4)).toBe(tooLarge);
            return {code: 0, output: new TextEncoder().encode('{}')};
        });
        expect(result.status).toBe('succeeded');
        expect(sink.size).toBe(FOUR_GIB + 8);
        expect(latin1(sink.bytesAt(0, 4))).toBe('h\0\0d');
        expect(latin1(sink.bytesAt(FOUR_GIB + 4, 4))).toBe('tail');
        expect(sink.chunks.reduce((total, chunk) => total + chunk.bytes.byteLength, 0)).toBeLessThan(16);
    });

    it.each([
        ['a full store', (sink: SparseSyncAccessHandle) => Object.assign(sink, {quota: 2}), 'QuotaExceededError'],
        [
            'a store that keeps fewer bytes',
            (sink: SparseSyncAccessHandle) => Object.assign(sink, {quota: 2, shortWrites: true}),
            'QuotaExceededError',
        ],
        [
            'another store failure',
            (sink: SparseSyncAccessHandle) => Object.assign(sink, {failWrite: new DOMException('The file was removed', 'NotFoundError')}),
            'NotFoundError',
        ],
    ])('keeps %s as the call result and refuses every later write', async (_label, configure, errorName) => {
        const sink = configure(new SparseSyncAccessHandle());
        const seen: number[] = [];
        let message = '';
        const result = await runScripted({sources: [], reader, sink}, (host, memory) => {
            seen.push(host.evb_host_sink_write(0, 1024, 8));
            message = lastError(host, memory);
            const writes = sink.writes;
            seen.push(host.evb_host_sink_write(8, 1024, 8), host.evb_host_sink_zero_fill(16, 8));
            seen.push(sink.writes - writes);
            return {code: -1, error: JSON.stringify({code: 'io', message})};
        });
        expect(seen).toEqual([io, io, io, 0]);
        expect(message).toMatch(/^Writing the combined PDF failed: /u);
        expect(result).toMatchObject({status: 'sink-failed', error: {name: errorName}});
    });

    it('refuses a zero fill the store cannot extend as a full store', async () => {
        const sink = Object.assign(new SparseSyncAccessHandle(), {quota: 1024});
        const result = await runScripted({sources: [], reader, sink}, (host) => {
            expect(host.evb_host_sink_zero_fill(0, 4096)).toBe(io);
            return {code: -1, error: JSON.stringify({code: 'io', message: 'full'})};
        });
        expect(result).toMatchObject({status: 'sink-failed', error: {name: 'QuotaExceededError'}});
    });

    it('reports page progress, answers a cancel poll silently, and refuses every call once canceled', async () => {
        const progress: Array<[number, number]> = [];
        let canceled = false;
        const seen: number[] = [];
        let message = '';
        await runScripted(
            {
                sources: [new SyncReadableBlob(new Uint8Array(4))],
                reader,
                sink: new SparseSyncAccessHandle(),
                onProgress: (processed, total) => progress.push([processed, total]),
                isCancelled: () => canceled,
            },
            (host, memory) => {
                seen.push(host.evb_host_progress(1, 3));
                // u32::MAX twice, as the engine polls for cancellation: signed in JavaScript.
                seen.push(host.evb_host_progress(-1, -1));
                seen.push(host.evb_host_progress(5, 3));
                canceled = true;
                seen.push(
                    host.evb_host_progress(2, 3),
                    host.evb_host_input_open(0),
                    host.evb_host_input_read(1, 0, 1024, 4),
                    host.evb_host_sink_write(0, 1024, 4),
                    host.evb_host_sink_zero_fill(0, 4),
                );
                message = lastError(host, memory, 9);
                return {code: -1, error: JSON.stringify({code: 'io', message: 'cancelled'})};
            },
        );
        expect(progress).toEqual([
            [1, 3],
            [3, 3],
        ]);
        expect(seen).toEqual([0, 0, 0, cancelled, cancelled, cancelled, cancelled, cancelled]);
        // The message is cut to the engine's buffer.
        expect(message).toBe('PDF image');
    });

    it('answers calls made outside a running call as invalid', async () => {
        vi.resetModules();
        const module = await import('@app/platform/browser-api/browserPdfImageCombineHost');
        const memory = new WebAssembly.Memory({initial: 1});
        const host = module.createImageCombineHostImports(() => memory).evb_host as THost;
        expect(host.evb_host_input_open(0)).toBe(invalidRequest);
        expect(host.evb_host_sink_write(0, 8, 4)).toBe(invalidRequest);
        expect(host.evb_host_progress(0, 1)).toBe(invalidRequest);
        expect(host.evb_host_input_len(1)).toBe(-1);
        expect(host.evb_host_last_error(8, 16)).toBe(0);
    });
});

interface IWorkerReply {
    id: number;
    type?: string;
    ok: boolean;
    data?: {status: string; outputLength?: number; pageCount?: number; wasmMemoryBytes?: number; reason?: string} | Uint8Array;
    error?: string;
    errorEnvelope?: {code: string; message: string};
    engineSha256?: string;
    processed?: number;
    total?: number;
}

type TWorkerOptions = {hostWasm?: 'shipped' | 'missing' | 'zero-import'; store?: 'sync' | 'no-sync' | 'none'; fileReader?: boolean};

/**
 * The combine worker in this thread: its engines come from public/wasm, Blobs read through `FileReaderSync`,
 * and store files are sparse `FileSystemSyncAccessHandle`s behind `navigator.storage`.
 */
async function startCombineWorker(options: TWorkerOptions = {}) {
    vi.resetModules();
    let listener: ((event: MessageEvent<unknown>) => Promise<void>) | undefined;
    const posted: IWorkerReply[] = [];
    const onPost: {current: ((message: IWorkerReply) => void) | null} = {current: null};
    vi.stubGlobal('self', {
        location: {href: 'https://viewer.test/workspace'},
        addEventListener: (_type: string, handler: typeof listener) => {
            listener = handler;
        },
        postMessage: (message: IWorkerReply) => {
            posted.push(message);
            onPost.current?.(message);
        },
    });
    vi.stubGlobal('fetch', async (url: string) => {
        const name = String(url).split('/').at(-1)!.split('?')[0];
        const host = options.hostWasm ?? 'shipped';
        const bytes =
            name === 'evb-pdf-image-combine-host.wasm'
                ? host === 'missing'
                    ? null
                    : host === 'zero-import'
                      ? zeroImportWasm
                      : hostWasm
                : name === 'evb-pdf-image-combine.wasm'
                  ? zeroImportWasm
                  : null;
        return bytes === null
            ? new Response('Not found', {status: 404})
            : new Response(bytes.slice(), {headers: {'content-type': 'application/wasm'}});
    });
    if (options.fileReader !== false) {
        stubFileReaderSync();
    }
    const files =
        options.store === 'none'
            ? new Map<string, IStoreFile>()
            : stubOriginPrivateFileSystem({withoutSyncAccess: options.store === 'no-sync'});
    if (options.store === 'none') {
        vi.stubGlobal('navigator', {});
    }
    await import('@app/platform/browser-api/browserPdfCombine.worker');
    const workerListener = listener!;
    let nextId = 1;
    const run = async (type: string, payload: Record<string, unknown>) => {
        const id = nextId;
        nextId += 1;
        await workerListener({data: {id, type, payload, requireEngineIdentity: true}} as MessageEvent<unknown>);
        return {
            reply: posted.filter((message) => message.id === id && message.type !== 'progress').at(-1)!,
            progress: posted.filter((message) => message.id === id && message.type === 'progress'),
        };
    };
    return {run, files, workerListener, onPost};
}

function fileInput(fileName: string, bytes: Uint8Array) {
    return {fileName, blob: new SyncReadableBlob(bytes)};
}

describe('browser file-backed image combine on the shipped host engine', () => {
    it('ships a module whose only imports are the evb_host ABI', () => {
        const module = new WebAssembly.Module(hostWasm);
        expect(
            WebAssembly.Module.imports(module)
                .map(({module: name, name: field, kind}) => `${name}.${field}:${kind}`)
                .sort(),
        ).toEqual(PDF_IMAGE_COMBINE_HOST_IMPORT_NAMES.map((name) => `evb_host.${name}:function`));
        expect(WebAssembly.Module.imports(new WebAssembly.Module(zeroImportWasm))).toEqual([]);
        // The browser's copy is the build desktop packages.
        const desktopCopy = join(process.cwd(), 'resources/wasm/evb-pdf-image-combine-host.wasm');
        expect(sha256(readFileSync(desktopCopy))).toBe(sha256(hostWasm));
    });

    it('combines a rotated JPEG, a PNG and a two-frame TIFF into a store file, byte for byte as desktop does', async () => {
        const jpeg = createJpeg(180, 90, '#c83232', 6);
        const png = createPng(120, 80, '#3264c8');
        const tiff = createTwoFrameTiff();
        const {run, files} = await startCombineWorker();

        const {reply, progress} = await run('combineImageFiles', {
            inputs: [fileInput('01-rotated.jpg', jpeg), fileInput('02-page.png', png), fileInput('03-frames.tif', tiff)],
            output: 'scratch/combined.pdf',
        });

        expect(reply.ok, reply.error).toBe(true);
        const file = files.get('combined.pdf')!;
        expect(reply.data).toMatchObject({status: 'written', pageCount: 4, outputLength: file.handle.size});
        expect(reply.engineSha256).toBe(sha256(hostWasm));
        expect(file).toMatchObject({locked: false, handle: {closed: true}});
        expect(file.handle.flushes).toBeGreaterThan(0);
        expect(progress.length).toBeGreaterThan(0);
        expect(progress.at(-1)).toMatchObject({processed: 3, total: 3});

        const browserPdf = file.handle.content();
        const pdf = await PDFDocument.load(browserPdf);
        expect(pdf.getPageCount()).toBe(4);
        const sizes = effectivePageSizes(pdf);
        expect(sizes[0]!.width / sizes[0]!.height).toBeCloseTo(0.5, 2);
        expect(sizes[1]!.width / sizes[1]!.height).toBeCloseTo(1.5, 2);
        expect(sizes[2]!.width / sizes[2]!.height).toBeCloseTo(1.4, 2);
        expect(sizes[3]!.width / sizes[3]!.height).toBeCloseTo(1, 2);
        const browserPath = join(workDir, 'browser-combined.pdf');
        writeFileSync(browserPath, browserPdf);
        checkWithIndependentReaders(browserPath, 4);

        // Desktop's runner over the same files and EXIF transforms.
        const paths = [
            ['01-rotated.jpg', jpeg],
            ['02-page.png', png],
            ['03-frames.tif', tiff],
        ].map(([name, bytes]) => {
            const path = join(workDir, name as string);
            writeFileSync(path, bytes as Uint8Array);
            return path;
        });
        const runner = createPdfImageCombineHostWasmRunner(await loadPdfImageCombineHostWasmModule(HOST_WASM_PATH));
        try {
            const desktopPath = join(workDir, 'desktop-combined.pdf');
            runner.combineImagesToFile({inputPaths: paths, outputPath: desktopPath, rotationDegrees: [90, 0, 0]});
            expect(sha256(readFileSync(desktopPath))).toBe(sha256(browserPdf));
        } finally {
            runner.dispose();
        }
    });

    it('writes a PDF past 4 GiB through zero fills, which qpdf and pdfinfo read across the 32-bit boundary', async () => {
        await startCombineWorker();
        const {combineImageFilesIntoStoreFile} = await import('@app/platform/browser-api/browserPdfImageCombineHost');
        const files = stubOriginPrivateFileSystem();

        const result = await combineImageFilesIntoStoreFile(
            [fileInput('before-4gib.png', createPng(4, 4, '#2a2a2a')), fileInput('after-4gib.png', createPng(6, 4, '#d2d2d2'))],
            'scratch/over-4gib.pdf',
            {sparseFiller: {afterPageSpecs: 1, byteLength: FOUR_GIB + 4096}},
        );

        const handle = files.get('over-4gib.pdf')!.handle;
        expect(result).toMatchObject({status: 'written', pageCount: 2, outputLength: handle.size});
        expect(handle.size).toBeGreaterThan(FOUR_GIB);
        // The gap was a truncation: what the store holds is the two pages and the cross-reference.
        expect(handle.chunks.reduce((total, chunk) => total + chunk.bytes.byteLength, 0)).toBeLessThan(2 * MiB);
        expect(latin1(handle.bytesAt(0, 9))).toBe('%PDF-1.4\n');
        const tail = latin1(handle.bytesAt(handle.size - 2048, 2048));
        expect(tail).toContain('/Count 2');
        const startxref = Number(/startxref\n(\d+)\n%%EOF\n$/u.exec(tail)![1]);
        expect(startxref).toBeGreaterThan(0xffff_ffff);

        const info = checkWithIndependentReaders(materializeSparse(handle, 'over-4gib.pdf'), 2);
        expect(Number(/File size:\s+(\d+)/u.exec(info)![1])).toBe(handle.size);
    });

    it('reads a range of a Blob past 4 GiB through the engine', async () => {
        await startCombineWorker();
        const {callImageCombineHost, loadImageCombineHostWasm} = await import('@app/platform/browser-api/browserPdfImageCombineHost');
        const payload = new TextEncoder().encode('LOWER-SIDE-OF-4GIB-BOUNDARY|UPPER-SIDE-OF-4GIB-BOUNDARY');
        const at = FOUR_GIB - 27;
        const blob = new SparseBlob(FOUR_GIB + 8192, [{at, bytes: payload}]);

        const result = callImageCombineHost(
            await loadImageCombineHostWasm(),
            {operation: {kind: 'read-source-range', sourceIndex: 0, offset: at, len: payload.byteLength}},
            {
                sources: [blob],
                reader: new (
                    globalThis as unknown as {FileReaderSync: new () => {readAsArrayBuffer(blob: Blob): ArrayBuffer}}
                ).FileReaderSync(),
                maxInputBytes: null,
            },
        );

        expect(result.status).toBe('succeeded');
        expect(latin1((result as {output: Uint8Array}).output)).toBe(latin1(payload));
    });

    it.each([
        ['is full', {quota: 64}],
        ['keeps fewer bytes than written', {quota: 64, shortWrites: true}],
    ])('answers storage-full when the store %s, leaving the file empty and unlocked', async (_label, limits) => {
        const {run, files} = await startCombineWorker();
        const handle = Object.assign(new SparseSyncAccessHandle(), limits);
        files.set('full.pdf', {handle, locked: false});

        const {reply} = await run('combineImageFiles', {
            inputs: [fileInput('page.png', createPng(64, 64, '#123456'))],
            output: 'scratch/full.pdf',
        });

        expect(reply).toMatchObject({ok: true, data: {status: 'storage-full'}});
        expect(files.get('full.pdf')).toMatchObject({locked: false, handle: {size: 0, closed: true}});
    });

    it('fails another store error closed: an io error, and the file empty and unlocked', async () => {
        const {run, files} = await startCombineWorker();
        const handle = Object.assign(new SparseSyncAccessHandle(), {failWrite: new DOMException('The file was removed', 'NotFoundError')});
        files.set('broken.pdf', {handle, locked: false});

        const {reply} = await run('combineImageFiles', {
            inputs: [fileInput('page.png', createPng(64, 64, '#123456'))],
            output: 'scratch/broken.pdf',
        });

        expect(reply.ok).toBe(false);
        expect(reply.errorEnvelope).toEqual({code: 'io', message: 'Writing the combined PDF failed: The file was removed'});
        expect(files.get('broken.pdf')).toMatchObject({locked: false, handle: {size: 0, closed: true}});
    });

    it('refuses a malformed image with the engine error, leaving the file empty and unlocked', async () => {
        const {run, files} = await startCombineWorker();

        const {reply} = await run('combineImageFiles', {
            inputs: [fileInput('broken.png', new TextEncoder().encode('\x89PNG\r\n\x1a\nnot a png at all'))],
            output: 'scratch/malformed.pdf',
        });

        expect(reply.ok).toBe(false);
        expect(reply.errorEnvelope?.message.length).toBeGreaterThan(0);
        expect(files.get('malformed.pdf')).toMatchObject({locked: false, handle: {size: 0, closed: true}});
    });

    it('fails when another context holds the store file, leaving its bytes to that owner', async () => {
        const {run, files} = await startCombineWorker();
        const handle = new SparseSyncAccessHandle();
        handle.write(new TextEncoder().encode('owned'), {at: 0});
        files.set('held.pdf', {handle, locked: true});

        const {reply} = await run('combineImageFiles', {
            inputs: [fileInput('page.png', createPng(8, 8, '#000'))],
            output: 'scratch/held.pdf',
        });

        expect(reply.ok).toBe(false);
        expect(latin1(handle.content())).toBe('owned');
    });

    it.each([
        ['without an origin private file system', {store: 'none'}, 'This browser has no origin private file system'],
        ['without synchronous store access', {store: 'no-sync'}, 'This browser cannot write store files synchronously'],
        ['without a synchronous file reader', {fileReader: false}, 'This browser cannot read files synchronously in a worker'],
        ['when the host engine is not served', {hostWasm: 'missing'}, 'The file-backed image combine engine could not be loaded'],
        ['when the served engine is not the host ABI', {hostWasm: 'zero-import'}, 'does not match this version of the app'],
    ] as const)('answers unavailable %s, and the in-memory combine still runs', async (_label, options: TWorkerOptions, reason) => {
        const png = createPng(32, 32, '#808080');
        const {run} = await startCombineWorker(options);

        const {reply} = await run('combineImageFiles', {inputs: [fileInput('page.png', png)], output: 'scratch/unavailable.pdf'});
        expect(reply).toMatchObject({ok: true, data: {status: 'unavailable'}});
        expect((reply.data as {reason: string}).reason).toContain(reason);

        const fallback = await run('combinePdfs', {inputs: [{fileName: 'page.png', data: png}]});
        expect(fallback.reply.ok).toBe(true);
        expect(fallback.reply.engineSha256).toBe(sha256(zeroImportWasm));
        expect((await PDFDocument.load(fallback.reply.data as Uint8Array)).getPageCount()).toBe(1);
    });

    it('refuses requests that name an unsupported image or an unsafe store path before running', async () => {
        const {run, files} = await startCombineWorker();
        for (const payload of [
            {inputs: [fileInput('icon.bmp', new Uint8Array(8))], output: 'scratch/x.pdf'},
            {inputs: [], output: 'scratch/x.pdf'},
            {inputs: [fileInput('page.png', new Uint8Array(8))], output: '../x.pdf'},
            {inputs: [fileInput('page.png', new Uint8Array(8))], output: 'scratch//x.pdf'},
            {inputs: [{fileName: 'page.png', data: new Uint8Array(8)}], output: 'scratch/x.pdf'},
        ]) {
            const {reply} = await run('combineImageFiles', payload);
            expect(reply).toMatchObject({ok: false, error: 'Invalid browser PDF combine worker request'});
        }
        expect(files.size).toBe(0);
    });
});

/**
 * A JPEG of `size` bytes generated by range: a small real image after `size` bytes of comment segments, as a
 * scanner's padded file. Slices are produced on read, so no test ever holds the file.
 */
class PaddedJpegBlob extends Blob {
    private static readonly SEGMENT = 65537;

    public constructor(
        private readonly jpeg: Uint8Array,
        private readonly segments: number,
        private readonly from = 0,
        private readonly to = 2 + segments * PaddedJpegBlob.SEGMENT + jpeg.byteLength - 2,
    ) {
        super([]);
    }

    public override get size() {
        return this.to - this.from;
    }

    public override slice(start = 0, end = this.size) {
        return new PaddedJpegBlob(this.jpeg, this.segments, this.from + start, Math.min(this.from + end, this.to));
    }

    public read() {
        const bytes = new Uint8Array(this.size).fill(0x41);
        const tailStart = 2 + this.segments * PaddedJpegBlob.SEGMENT;
        const place = (source: Uint8Array, at: number) => {
            const start = Math.max(at, this.from);
            const end = Math.min(at + source.byteLength, this.to);
            if (start < end) {
                bytes.set(source.subarray(start - at, end - at), start - this.from);
            }
        };
        place(this.jpeg.subarray(0, 2), 0);
        const header = Uint8Array.of(0xff, 0xfe, 0xff, 0xff);
        const firstSegment = Math.max(0, Math.floor((this.from - 2) / PaddedJpegBlob.SEGMENT));
        for (let segment = firstSegment; segment < this.segments; segment += 1) {
            const at = 2 + segment * PaddedJpegBlob.SEGMENT;
            if (at >= this.to) {
                break;
            }
            place(header, at);
        }
        place(this.jpeg.subarray(2), tailStart);
        return bytes;
    }
}

/**
 * An output file that keeps the small writes, where the PDF's structure is, whole, and of a large write (the engine
 * hands each passed-through image over in one) only its first and last bytes, so a multi-GiB output is checked by
 * its cross-reference without being held.
 */
class StructureKeepingHandle extends SparseSyncAccessHandle {
    private static readonly WHOLE_WRITE_BYTES = 4 * MiB;
    private static readonly EDGE_BYTES = 16;
    public readonly digest = createHash('sha256');
    public sequentialEnd = 0;
    public dropped = 0;
    public largestWrite = 0;

    public override write(view: Uint8Array, {at}: {at: number}) {
        expect(at).toBe(this.sequentialEnd);
        this.digest.update(view);
        this.sequentialEnd = at + view.byteLength;
        this.largestWrite = Math.max(this.largestWrite, view.byteLength);
        if (view.byteLength <= StructureKeepingHandle.WHOLE_WRITE_BYTES) {
            return super.write(view, {at});
        }
        const edge = StructureKeepingHandle.EDGE_BYTES;
        super.write(view.subarray(0, edge), {at});
        super.write(view.subarray(view.byteLength - edge), {at: at + view.byteLength - edge});
        this.dropped += view.byteLength - 2 * edge;
        return view.byteLength;
    }

    /** Up to `length` bytes at `at`, through kept writes only: it ends where a dropped write begins. */
    public kept(at: number, length: number) {
        let text = '';
        let next = at;
        while (next < at + length) {
            const chunk = this.chunks.find((candidate) => candidate.at <= next && next < candidate.at + candidate.bytes.byteLength);
            if (!chunk) {
                break;
            }
            const end = Math.min(at + length, chunk.at + chunk.bytes.byteLength);
            text += latin1(chunk.bytes.subarray(next - chunk.at, end - chunk.at));
            next = end;
        }
        if (text.length === 0) {
            throw new Error(`No kept write holds byte ${at}`);
        }
        return text;
    }
}

/** An object's text up to and including the `stream` keyword line, or up to `endobj` for an object without one. */
function objectHead(text: string) {
    const stream = text.indexOf('stream\n');
    const end = text.indexOf('endobj');
    if (stream >= 0 && (end < 0 || stream < end)) {
        return text.slice(0, stream + 'stream\n'.length);
    }
    return end >= 0 ? text.slice(0, end) : text;
}

describe('browser file-backed image combine past the wasm32 request ceiling', () => {
    it('combines five 435 MiB JPEGs, 2.1 GiB in all, into one PDF past 0x7fff_ffff with per-page memory', async () => {
        const jpeg = createJpeg(32, 24, '#406080');
        const segments = Math.ceil((435 * MiB) / 65537);
        const inputs = Array.from({length: 5}, (_, index) => ({
            fileName: `scan-${index + 1}.jpg`,
            blob: new PaddedJpegBlob(jpeg, segments),
        }));
        const totalInput = inputs.reduce((total, input) => total + input.blob.size, 0);
        expect(totalInput).toBeGreaterThan(0x7fff_ffff);
        const {run, files} = await startCombineWorker();
        const handle = new StructureKeepingHandle();
        files.set('aggregate.pdf', {handle, locked: false});

        const {reply, progress} = await run('combineImageFiles', {inputs, output: 'scratch/aggregate.pdf'});

        expect(reply.ok, reply.error).toBe(true);
        expect(reply.data).toMatchObject({status: 'written', pageCount: 5, outputLength: handle.size});
        expect(progress.at(-1)).toMatchObject({processed: 5, total: 5});
        expect(handle.size).toBeGreaterThan(totalInput);
        expect(handle.dropped).toBeGreaterThan(0x7fff_ffff);
        // Each image reaches the store in one write straight from the engine's memory.
        expect(handle.largestWrite).toBe(inputs[0]!.blob.size);
        // One page's admission at a time: the engine's memory stays far below the job.
        expect((reply.data as {wasmMemoryBytes: number}).wasmMemoryBytes).toBeLessThan(1536 * MiB);

        // The classic cross-reference: every object where its offset says, the last pages past 2 GiB.
        const tail = latin1(handle.bytesAt(handle.size - 4096, 4096));
        const startxref = Number(/startxref\n(\d+)\n%%EOF\n$/u.exec(tail)![1]);
        expect(startxref).toBeGreaterThan(0x7fff_ffff);
        const xref = /xref\n0 (\d+)\n([\s\S]*?)trailer/u.exec(handle.kept(startxref, handle.size - startxref))!;
        const offsets = xref[2]!
            .trim()
            .split('\n')
            .map((line) => line.trim().split(' '))
            .filter(([, , kind]) => kind === 'n')
            .map(([offset]) => Number(offset));
        expect(offsets).toHaveLength(Number(xref[1]) - 1);
        offsets.forEach((offset, index) => expect(handle.kept(offset, 16)).toMatch(new RegExp(`^${index + 1} 0 obj`, 'u')));
        expect(offsets.filter((offset) => offset > 0x7fff_ffff).length).toBeGreaterThan(0);

        // Each image is its JPEG passed through whole: the stream starts with SOI and a comment, ends with EOI.
        const imageStreams = offsets
            .map((offset) => ({offset, header: objectHead(handle.kept(offset, 512))}))
            .filter(({header}) => header.includes('/Filter /DCTDecode'));
        expect(imageStreams).toHaveLength(5);
        for (const {offset, header} of imageStreams) {
            expect(Number(/\/Length (\d+)/u.exec(header)![1])).toBe(inputs[0]!.blob.size);
            const dataStart = offset + header.indexOf('stream\n') + 'stream\n'.length;
            expect(handle.kept(dataStart, 4)).toBe('\xff\xd8\xff\xfe');
            expect(handle.kept(dataStart + inputs[0]!.blob.size - 2, 12)).toBe('\xff\xd9\nendstream');
        }
        expect(tail).toContain('/Count 5');
    }, 60_000);
});

describe('browser file-backed image combine through its client', () => {
    async function startClient(options: {hang?: boolean} = {}) {
        const worker = await startCombineWorker();
        const workers: {terminated: boolean}[] = [];
        class InProcessCombineWorker extends EventTarget {
            public terminated = false;

            public constructor() {
                super();
                workers.push(this);
                worker.onPost.current = (message) => {
                    if (!this.terminated) {
                        this.dispatchEvent(new MessageEvent('message', {data: message}));
                    }
                };
            }

            public postMessage(message: unknown) {
                if (!options.hang) {
                    queueMicrotask(() => void worker.workerListener({data: message} as MessageEvent<unknown>));
                }
            }

            public terminate() {
                this.terminated = true;
            }
        }
        vi.stubGlobal('window', {});
        vi.stubGlobal('Worker', InProcessCombineWorker);
        const client = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');
        return {...worker, client, workers};
    }

    it('returns the receipt and forwards page progress', async () => {
        const {client, files} = await startClient();
        const progress: Array<[number, number]> = [];

        const result = await client.combineBrowserImageFilesIntoStoreFile(
            [fileInput('a.png', createPng(16, 16, '#111')), fileInput('b.jpg', createJpeg(16, 8, '#eee'))],
            'scratch/client.pdf',
            {onProgress: (processed, total) => progress.push([processed, total])},
        );

        expect(result).toMatchObject({status: 'written', pageCount: 2, outputLength: files.get('client.pdf')!.handle.size});
        expect(progress.at(-1)).toEqual([2, 2]);
    });

    it('ends the worker, which releases the store file, when the caller cancels or the combine times out', async () => {
        const {client, workers} = await startClient({hang: true});
        const controller = new AbortController();
        const canceled = client.combineBrowserImageFilesIntoStoreFile(
            [fileInput('a.png', createPng(8, 8, '#000'))],
            'scratch/canceled.pdf',
            {
                signal: controller.signal,
            },
        );
        await vi.waitFor(() => expect(workers).toHaveLength(1));
        controller.abort();
        await expect(canceled).rejects.toMatchObject({name: 'AbortError'});
        expect(workers[0]!.terminated).toBe(true);

        const timedOut = client.combineBrowserImageFilesIntoStoreFile(
            [fileInput('a.png', createPng(8, 8, '#000'))],
            'scratch/timeout.pdf',
            {
                timeoutMs: 20,
            },
        );
        await expect(timedOut).rejects.toThrow(/timed out/u);
        expect(workers.at(-1)!.terminated).toBe(true);
    });
});
