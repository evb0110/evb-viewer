import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { closeSync, ftruncateSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync, writeSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createCanvas } from '@napi-rs/canvas';
import { PDFDocument } from 'pdf-lib';
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import type { INativeWasmTool } from '@app/platform/browser/nativeWasmTool';
import { encodeMultiPageTiffHeader } from '@pdf-core/tiffEncoding';
import { PDF_IMAGE_COMBINE_HOST_IMPORT_NAMES, PDF_IMAGE_COMBINE_HOST_STATUS } from '@contracts/pdfImageCombineHostAbi';
import { createPdfImageCombineHostWasmRunner, loadPdfImageCombineHostWasmModule } from '@node-runtime/pdfImageCombineHostWasmRunner';
import {
    SparseBlob,
    SparseSyncAccessHandle,
    stubFileReaderSync,
    stubOriginPrivateFileSystem,
    SyncReadableBlob,
    type IStoreFile,
} from '@tests/helpers/browserStoreFakes';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';

const MiB = 1024 * 1024;
const FOUR_GIB = 4 * 1024 * MiB;
const HOST_WASM_PATH = join(process.cwd(), 'public/wasm/evb-pdf-image-combine-host.wasm');
// A valid module without the combiner's ABI, such as a stale or foreign file served at its path.
const FOREIGN_WASM = Uint8Array.of(0, 0x61, 0x73, 0x6d, 1, 0, 0, 0);

let hostWasm: Uint8Array<ArrayBuffer>;
let workDir: string;

beforeAll(() => {
    hostWasm = new Uint8Array(readFileSync(HOST_WASM_PATH));
    workDir = mkdtempSync(join(process.env.TMPDIR ?? tmpdir(), 'evb-host-combine-'));
});

afterAll(() => {
    rmSync(workDir, { recursive: true, force: true });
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
        { width: 140, height: 100, rgba: [40, 120, 210, 255] },
        { width: 100, height: 100, rgba: [30, 160, 80, 255] },
    ];
    const payloads = frames.map(({ width, height, rgba }) => {
        const bytes = new Uint8Array(width * height * 4);
        for (let offset = 0; offset < bytes.length; offset += 4) {
            bytes.set(rgba, offset);
        }
        return bytes;
    });
    const { header, firstDataOffset, totalByteLength } = encodeMultiPageTiffHeader(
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
        const { width, height } = page.getSize();
        const rotation = ((page.getRotation().angle % 360) + 360) % 360;
        return rotation === 90 || rotation === 270 ? { width: height, height: width } : { width, height };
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
    const result = spawnSync(command, ['--version'], { stdio: 'ignore' });
    return result.error === undefined && result.status === 0;
}

/** Checks a PDF with qpdf (where installed) and Poppler's pdfinfo, which read it independently of this engine. */
function checkWithIndependentReaders(path: string, pageCount: number) {
    if (hasBinary('qpdf')) {
        const check = spawnSync('qpdf', ['--check', path], { encoding: 'utf8' });
        expect(check.status, check.stderr + check.stdout).toBe(0);
    }
    const info = execFileSync(resolveExternalPdfOracle('pdfinfo'), [path], { encoding: 'utf8' });
    expect(info).toMatch(new RegExp(`Pages:\\s+${pageCount}\\b`, 'u'));
    return info;
}

describe('browser evb_host imports', () => {
    const { io } = PDF_IMAGE_COMBINE_HOST_STATUS;

    type THost = Record<(typeof PDF_IMAGE_COMBINE_HOST_IMPORT_NAMES)[number], (...args: number[]) => number>;

    /**
     * Runs `script` as the engine would, through `callImageCombineHost`: the script calls the host imports on
     * linear memory and returns the engine's result code and output.
     */
    async function runScripted(
        session: Parameters<typeof import('@app/platform/browser-api/browserPdfImageCombineHost').callImageCombineHost>[2],
        script: (host: THost, memory: WebAssembly.Memory) => { code: number; output?: Uint8Array; error?: string },
    ) {
        vi.resetModules();
        const module = await import('@app/platform/browser-api/browserPdfImageCombineHost');
        // Room for one bounded 8 MiB read at 64 KiB.
        const memory = new WebAssembly.Memory({ initial: 160 });
        const host = module.imageCombineHostImports.evb_host;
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
        return module.callImageCombineHost(tool, { operation: { kind: 'pdf-session-abort' } }, session);
    }

    const lastError = (host: THost, memory: WebAssembly.Memory, maxLength = 1024) => {
        const length = host.evb_host_last_error(8, maxLength);
        return new TextDecoder().decode(new Uint8Array(memory.buffer, 8, length));
    };
    const reader = { readAsArrayBuffer: (blob: Blob) => (blob as SyncReadableBlob | SparseBlob).read().buffer as ArrayBuffer };

    it('shares eight read blocks across input handles and copies across block boundaries', async () => {
        const block = 256 * 1024;
        const source = new SparseBlob(9 * block, [{ at: block - 1, bytes: Uint8Array.of(41, 42) }]);
        const other = new SyncReadableBlob(Uint8Array.of(43));
        const readAsArrayBuffer = vi.fn(reader.readAsArrayBuffer);
        await runScripted({ sources: [source, other, source], reader: { readAsArrayBuffer } }, (host, memory) => {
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
            return { code: 0, output: new TextEncoder().encode('{}') };
        });
    });

    it('reports a short host read as I/O and rereads the block on the next attempt', async () => {
        const source = new SyncReadableBlob(Uint8Array.of(41, 42));
        const readAsArrayBuffer = vi.fn(reader.readAsArrayBuffer).mockReturnValueOnce(new ArrayBuffer(1));
        await runScripted({ sources: [source], reader: { readAsArrayBuffer } }, (host, memory) => {
            const handle = host.evb_host_input_open(0);
            expect(host.evb_host_input_read(handle, 0, 1024, 2)).toBe(io);
            expect(lastError(host, memory)).toBe('Input 0 ended at 1 bytes, not 2');
            expect(host.evb_host_input_read(handle, 0, 1024, 2)).toBe(2);
            expect([...new Uint8Array(memory.buffer, 1024, 2)]).toEqual([41, 42]);
            return { code: 0, output: new TextEncoder().encode('{}') };
        });
        expect(readAsArrayBuffer).toHaveBeenCalledTimes(2);
    });
});

interface IWorkerReply {
    id: number;
    type?: string;
    ok: boolean;
    data?: { status: string; outputLength?: number; pageCount?: number; wasmMemoryBytes?: number; reason?: string } | Uint8Array;
    error?: string;
    errorEnvelope?: { code: string; message: string };
    engineSha256?: string;
    processed?: number;
    total?: number;
}

interface IWorkerOptions {
    hostWasm?: 'shipped' | 'missing' | 'foreign';
    store?: 'sync' | 'no-sync' | 'none';
    fileReader?: boolean;
}

/**
 * The combine worker in this thread: its engines come from public/wasm, Blobs read through `FileReaderSync`,
 * and store files are sparse `FileSystemSyncAccessHandle`s behind `navigator.storage`.
 */
async function startCombineWorker(options: IWorkerOptions = {}) {
    vi.resetModules();
    let listener: ((event: MessageEvent<unknown>) => Promise<void>) | undefined;
    const posted: IWorkerReply[] = [];
    const onPost: { current: ((message: IWorkerReply) => void) | null } = { current: null };
    vi.stubGlobal('self', {
        location: { href: 'https://viewer.test/workspace' },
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
            name === 'evb-pdf-image-combine-host.wasm' ? (host === 'missing' ? null : host === 'foreign' ? FOREIGN_WASM : hostWasm) : null;
        return bytes === null
            ? new Response('Not found', { status: 404 })
            : new Response(bytes.slice(), { headers: { 'content-type': 'application/wasm' } });
    });
    if (options.fileReader !== false) {
        stubFileReaderSync();
    }
    const files =
        options.store === 'none'
            ? new Map<string, IStoreFile>()
            : stubOriginPrivateFileSystem({ withoutSyncAccess: options.store === 'no-sync' });
    if (options.store === 'none') {
        vi.stubGlobal('navigator', {});
    }
    await import('@app/platform/browser-api/browserPdfCombine.worker');
    const workerListener = listener!;
    let nextId = 1;
    const run = async (type: string, payload: Record<string, unknown>) => {
        const id = nextId;
        nextId += 1;
        await workerListener({ data: { id, type, payload, requireEngineIdentity: true } } as MessageEvent<unknown>);
        return {
            reply: posted.filter((message) => message.id === id && message.type !== 'progress').at(-1)!,
            progress: posted.filter((message) => message.id === id && message.type === 'progress'),
        };
    };
    return { run, files, workerListener, onPost };
}

function fileInput(fileName: string, bytes: Uint8Array) {
    return { fileName, blob: new SyncReadableBlob(bytes) };
}

describe('browser file-backed image combine on the shipped host engine', () => {
    it('ships a module whose only imports are the evb_host ABI', () => {
        const module = new WebAssembly.Module(hostWasm);
        expect(
            WebAssembly.Module.imports(module)
                .map(({ module: name, name: field, kind }) => `${name}.${field}:${kind}`)
                .sort(),
        ).toEqual(PDF_IMAGE_COMBINE_HOST_IMPORT_NAMES.map((name) => `evb_host.${name}:function`));
        // The same module carries the in-memory entry the combine of small and store-less jobs runs.
        expect(WebAssembly.Module.exports(module).map(({ name }) => name)).toEqual(
            expect.arrayContaining(['evb_pdf_image_combine_build_pdf', 'evb_pdf_image_combine_build_pdf_host']),
        );
        // The browser's copy is the build desktop packages.
        const desktopCopy = join(process.cwd(), 'resources/wasm/evb-pdf-image-combine-host.wasm');
        expect(sha256(readFileSync(desktopCopy))).toBe(sha256(hostWasm));
    });

    it('combines a rotated JPEG, a PNG and a two-frame TIFF into a store file, byte for byte as desktop does', async () => {
        const jpeg = createJpeg(180, 90, '#c83232', 6);
        const png = createPng(120, 80, '#3264c8');
        const tiff = createTwoFrameTiff();
        const { run, files } = await startCombineWorker();

        const { reply, progress } = await run('combineImageFiles', {
            inputs: [fileInput('01-rotated.jpg', jpeg), fileInput('02-page.png', png), fileInput('03-frames.tif', tiff)],
            output: 'scratch/combined.pdf',
        });

        expect(reply.ok, reply.error).toBe(true);
        const file = files.get('combined.pdf')!;
        expect(reply.data).toMatchObject({ status: 'written', pageCount: 4, outputLength: file.handle.size });
        expect(reply.engineSha256).toBe(sha256(hostWasm));
        expect(file).toMatchObject({ locked: false, handle: { closed: true } });
        expect(file.handle.flushes).toBeGreaterThan(0);
        expect(progress.length).toBeGreaterThan(0);
        expect(progress.at(-1)).toMatchObject({ processed: 3, total: 3 });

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
            runner.combineImagesToFile({ inputPaths: paths, outputPath: desktopPath, rotationDegrees: [90, 0, 0] });
            expect(sha256(readFileSync(desktopPath))).toBe(sha256(browserPdf));
        } finally {
            runner.dispose();
        }
    });

    it('writes a PDF past 4 GiB through zero fills, which qpdf and pdfinfo read across the 32-bit boundary', async () => {
        await startCombineWorker();
        const { combineImageFilesIntoStoreFile } = await import('@app/platform/browser-api/browserPdfImageCombineHost');
        const files = stubOriginPrivateFileSystem();

        const result = await combineImageFilesIntoStoreFile(
            [fileInput('before-4gib.png', createPng(4, 4, '#2a2a2a')), fileInput('after-4gib.png', createPng(6, 4, '#d2d2d2'))],
            'scratch/over-4gib.pdf',
            { sparseFiller: { afterPageSpecs: 1, byteLength: FOUR_GIB + 4096 } },
        );

        const handle = files.get('over-4gib.pdf')!.handle;
        expect(result).toMatchObject({ status: 'written', pageCount: 2, outputLength: handle.size });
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
        const { callImageCombineHost, loadImageCombineHostWasm } = await import('@app/platform/browser-api/browserPdfImageCombineHost');
        const payload = new TextEncoder().encode('LOWER-SIDE-OF-4GIB-BOUNDARY|UPPER-SIDE-OF-4GIB-BOUNDARY');
        const at = FOUR_GIB - 27;
        const blob = new SparseBlob(FOUR_GIB + 8192, [{ at, bytes: payload }]);

        const result = callImageCombineHost(
            await loadImageCombineHostWasm(),
            { operation: { kind: 'read-source-range', sourceIndex: 0, offset: at, len: payload.byteLength } },
            {
                sources: [blob],
                reader: new (
                    globalThis as unknown as { FileReaderSync: new () => { readAsArrayBuffer(blob: Blob): ArrayBuffer } }
                ).FileReaderSync(),
                maxInputBytes: null,
            },
        );

        expect(result.status).toBe('succeeded');
        expect(latin1((result as { output: Uint8Array }).output)).toBe(latin1(payload));
    });

    it.each([
        ['is full', { quota: 64 }],
        ['keeps fewer bytes than written', { quota: 64, shortWrites: true }],
    ])('answers storage-full when the store %s, leaving the file empty and unlocked', async (_label, limits) => {
        const { run, files } = await startCombineWorker();
        const handle = Object.assign(new SparseSyncAccessHandle(), limits);
        files.set('full.pdf', { handle, locked: false });

        const { reply } = await run('combineImageFiles', {
            inputs: [fileInput('page.png', createPng(64, 64, '#123456'))],
            output: 'scratch/full.pdf',
        });

        expect(reply).toMatchObject({ ok: true, data: { status: 'storage-full' } });
        expect(files.get('full.pdf')).toMatchObject({ locked: false, handle: { size: 0, closed: true } });
    });

    it('fails another store error closed: an io error, and the file empty and unlocked', async () => {
        const { run, files } = await startCombineWorker();
        const handle = Object.assign(new SparseSyncAccessHandle(), {
            failWrite: new DOMException('The file was removed', 'NotFoundError'),
        });
        files.set('broken.pdf', { handle, locked: false });

        const { reply } = await run('combineImageFiles', {
            inputs: [fileInput('page.png', createPng(64, 64, '#123456'))],
            output: 'scratch/broken.pdf',
        });

        expect(reply.ok).toBe(false);
        expect(reply.errorEnvelope).toEqual({ code: 'io', message: 'Writing the combined PDF failed: The file was removed' });
        expect(files.get('broken.pdf')).toMatchObject({ locked: false, handle: { size: 0, closed: true } });
    });

    it('fails when another context holds the store file, leaving its bytes to that owner', async () => {
        const { run, files } = await startCombineWorker();
        const handle = new SparseSyncAccessHandle();
        handle.write(new TextEncoder().encode('owned'), { at: 0 });
        files.set('held.pdf', { handle, locked: true });

        const { reply } = await run('combineImageFiles', {
            inputs: [fileInput('page.png', createPng(8, 8, '#000'))],
            output: 'scratch/held.pdf',
        });

        expect(reply.ok).toBe(false);
        expect(latin1(handle.content())).toBe('owned');
    });

    it.each([
        ['without an origin private file system', { store: 'none' }, 'This browser has no origin private file system'],
        ['without synchronous store access', { store: 'no-sync' }, 'This browser cannot write store files synchronously'],
        ['without a synchronous file reader', { fileReader: false }, 'This browser cannot read files synchronously in a worker'],
    ] as const)(
        'answers unavailable %s, and the in-memory combine runs on the same engine',
        async (_label, options: IWorkerOptions, reason) => {
            const png = createPng(32, 32, '#808080');
            const { run } = await startCombineWorker(options);

            const { reply } = await run('combineImageFiles', { inputs: [fileInput('page.png', png)], output: 'scratch/unavailable.pdf' });
            expect(reply).toMatchObject({ ok: true, data: { status: 'unavailable' } });
            expect((reply.data as { reason: string }).reason).toContain(reason);

            const fallback = await run('combinePdfs', { inputs: [{ fileName: 'page.png', data: png }] });
            expect(fallback.reply.ok).toBe(true);
            expect(fallback.reply.engineSha256).toBe(sha256(hostWasm));
            expect((await PDFDocument.load(fallback.reply.data as Uint8Array)).getPageCount()).toBe(1);
        },
    );

    it.each([
        ['when the engine is not served', { hostWasm: 'missing' }, 'The file-backed image combine engine could not be loaded'],
        ['when the served engine is not the combiner ABI', { hostWasm: 'foreign' }, 'does not match this version of the app'],
    ] as const)('answers unavailable %s, and the in-memory combine is unavailable too', async (_label, options: IWorkerOptions, reason) => {
        const png = createPng(32, 32, '#808080');
        const { run } = await startCombineWorker(options);

        const { reply } = await run('combineImageFiles', { inputs: [fileInput('page.png', png)], output: 'scratch/unavailable.pdf' });
        expect(reply).toMatchObject({ ok: true, data: { status: 'unavailable' } });
        expect((reply.data as { reason: string }).reason).toContain(reason);

        const fallback = await run('combinePdfs', { inputs: [{ fileName: 'page.png', data: png }] });
        expect(fallback.reply).toMatchObject({ ok: false, error: 'ERR_BROWSER_PDF_COMBINE_WASM_UNAVAILABLE' });
    });

    it('refuses requests that name an unsupported image or an unsafe store path before running', async () => {
        const { run, files } = await startCombineWorker();
        for (const payload of [
            { inputs: [fileInput('icon.bmp', new Uint8Array(8))], output: 'scratch/x.pdf' },
            { inputs: [], output: 'scratch/x.pdf' },
            { inputs: [fileInput('page.png', new Uint8Array(8))], output: '../x.pdf' },
            { inputs: [fileInput('page.png', new Uint8Array(8))], output: 'scratch//x.pdf' },
            { inputs: [{ fileName: 'page.png', data: new Uint8Array(8) }], output: 'scratch/x.pdf' },
        ]) {
            const { reply } = await run('combineImageFiles', payload);
            expect(reply).toMatchObject({ ok: false, error: 'Invalid browser PDF combine worker request' });
        }
        expect(files.size).toBe(0);
    });
});

describe('browser file-backed image combine through its client', () => {
    async function startClient(options: { hang?: boolean } = {}) {
        const worker = await startCombineWorker();
        const workers: { terminated: boolean }[] = [];
        class InProcessCombineWorker extends EventTarget {
            public terminated = false;

            public constructor() {
                super();
                workers.push(this);
                worker.onPost.current = (message) => {
                    if (!this.terminated) {
                        this.dispatchEvent(new MessageEvent('message', { data: message }));
                    }
                };
            }

            public postMessage(message: unknown) {
                if (!options.hang) {
                    queueMicrotask(() => void worker.workerListener({ data: message } as MessageEvent<unknown>));
                }
            }

            public terminate() {
                this.terminated = true;
            }
        }
        vi.stubGlobal('window', {});
        vi.stubGlobal('Worker', InProcessCombineWorker);
        const client = await import('@app/platform/browser-api/browserPdfCombineWorkerClient');
        return { ...worker, client, workers };
    }

    it('returns the receipt and forwards page progress', async () => {
        const { client, files } = await startClient();
        const progress: Array<[number, number]> = [];

        const result = await client.combineBrowserImageFilesIntoStoreFile(
            [fileInput('a.png', createPng(16, 16, '#111')), fileInput('b.jpg', createJpeg(16, 8, '#eee'))],
            'scratch/client.pdf',
            { onProgress: (processed, total) => progress.push([processed, total]) },
        );

        expect(result).toMatchObject({ status: 'written', pageCount: 2, outputLength: files.get('client.pdf')!.handle.size });
        expect(progress.at(-1)).toEqual([2, 2]);
    });

    it('ends the worker, which releases the store file, when the caller cancels or the combine times out', async () => {
        const { client, workers } = await startClient({ hang: true });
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
        await expect(canceled).rejects.toMatchObject({ name: 'AbortError' });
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

    it('includes imagePageWidthPoints in host build-pdf requests only when provided and applies matched widths in store output', async () => {
        const { buildImageCombineHostPdfRequest } = await import('@app/platform/browser-api/browserPdfImageCombineHost');
        const defaultRequest = buildImageCombineHostPdfRequest([{ fileName: 'a.png', rotationDegrees: 0 }]);
        expect(defaultRequest.operation).not.toHaveProperty('imagePageWidthPoints');

        const matchedRequest = buildImageCombineHostPdfRequest([{ fileName: 'a.png', rotationDegrees: 0 }], {
            imagePageWidthPoints: 595.276,
        });
        expect(matchedRequest.operation).toMatchObject({ kind: 'build-pdf', imagePageWidthPoints: 595.276 });

        const { client, files } = await startClient();
        const result = await client.combineBrowserImageFilesIntoStoreFile(
            [fileInput('a.png', createPng(16, 8, '#111')), fileInput('b.jpg', createJpeg(24, 12, '#eee', 6))],
            'scratch/matched-widths.pdf',
            { imagePageWidthPoints: 595.276 },
        );
        expect(result).toMatchObject({ status: 'written', pageCount: 2 });
        const pdf = await PDFDocument.load(files.get('matched-widths.pdf')!.handle.content());
        expect(effectivePageSizes(pdf)).toEqual([
            { width: expect.closeTo(595.276, 3), height: expect.closeTo(297.638, 3) },
            { width: expect.closeTo(595.276, 3), height: expect.closeTo(1190.552, 3) },
        ]);
    });
});
