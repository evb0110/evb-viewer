import {WasmJobCollector} from '@wasm-runtime/wasmJobTelemetry';
import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {decodePDFRawStream, PDFDocument, PDFName, PDFRawStream, PDFStream, PDFString} from 'pdf-lib';
import {afterEach, beforeAll, describe, expect, it, vi} from 'vitest';
import {mountQpdfFileOutput, type IQpdfFileStream, type IQpdfFileSystem} from '@app/platform/browser-api/browserQpdfFileSystem';
import {
    SparseBlob,
    SparseSyncAccessHandle,
    stubFileReaderSync,
    stubOriginPrivateFileSystem,
    SyncReadableBlob,
} from '@tests/helpers/browserStoreFakes';

const SEEK_SET = 0;
const SEEK_CUR = 1;
const SEEK_END = 2;
const GiB = 1024 ** 3;

/** The Emscripten file system calls a test drives directly, as qpdf's libc does. */
interface IEmscriptenFs extends IQpdfFileSystem {
    open(
        path: string,
        flags: string,
    ): IQpdfFileStream & {fd: number; stream_ops: {llseek(stream: object, offset: number | bigint, whence: number): number}};
    close(stream: object): void;
    read(stream: object, buffer: Uint8Array, offset: number, length: number, position?: number): number;
    llseek(stream: object, offset: number, whence: number): number;
    ftruncate(fd: number, length: number): void;
    stat(path: string): {size: number};
}

const qpdfMjsUrl = pathToFileURL(join(process.cwd(), 'public/wasm/evb-qpdf.mjs')).href;
let qpdfWasm: Uint8Array;
let qpdfModule: WebAssembly.Module;

beforeAll(async () => {
    qpdfWasm = new Uint8Array(await readFile(join(process.cwd(), 'public/wasm/evb-qpdf.wasm')));
    qpdfModule = await WebAssembly.compile(qpdfWasm.slice());
});

/** A fresh instance of the pinned qpdf engine, for its file system. */
async function createQpdfFileSystem() {
    const factory = ((await import(/* @vite-ignore */ qpdfMjsUrl)) as {default: (options: object) => Promise<{FS: IEmscriptenFs}>}).default;
    const instance = await factory({
        instantiateWasm(imports: WebAssembly.Imports, receive: (instance: WebAssembly.Instance, module: WebAssembly.Module) => void) {
            void WebAssembly.instantiate(qpdfModule, imports).then((created) => receive(created, qpdfModule));
            return {};
        },
        thisProgram: 'qpdf',
        print: () => {},
        printErr: () => {},
    });
    return instance.FS;
}

const latin1 = (text: string) => new Uint8Array(Buffer.from(text, 'latin1'));
const text = (bytes: Uint8Array) => Buffer.from(bytes).toString('latin1');

function errnoOf(call: () => unknown) {
    try {
        call();
    } catch (error) {
        return (error as {errno?: number}).errno;
    }
    return undefined;
}

// The store-file output mount on the pinned engine's own file system, driven as qpdf's libc drives it.
describe('qpdf store-file output mount', () => {
    it('writes, seeks, reads and truncates by position past 4 GiB, and commits by flushing and closing', async () => {
        const fs = await createQpdfFileSystem();
        const handle = new SparseSyncAccessHandle();
        handle.write(latin1('bytes of a stopped run'), {at: 0});
        const output = mountQpdfFileOutput(fs, handle, '/store', 'output.pdf');
        // The mount owns the file from its start.
        expect(handle.size).toBe(0);

        // qpdf's fopen("wb"): O_CREAT|O_TRUNC on the existing node.
        const stream = fs.open('/store/output.pdf', 'w+');
        expect(fs.write(stream, latin1('%PDF-head'), 0, 9)).toBe(9);
        expect(fs.llseek(stream, 0, SEEK_CUR)).toBe(9);
        expect(fs.llseek(stream, 0, SEEK_END)).toBe(9);
        const far = 5 * GiB + 3;
        expect(fs.llseek(stream, far, SEEK_SET)).toBe(far);
        expect(fs.stat('/store/output.pdf').size).toBe(9);
        expect(fs.write(stream, latin1('tail'), 0, 4)).toBe(4);
        expect(fs.stat('/store/output.pdf').size).toBe(far + 4);
        expect(handle.size).toBe(far + 4);
        expect(fs.llseek(stream, -4, SEEK_END)).toBe(far);
        const into = new Uint8Array(4);
        expect(fs.read(stream, into, 0, 4)).toBe(4);
        expect(text(into)).toBe('tail');
        expect(fs.read(stream, into, 0, 4, 2)).toBe(4);
        expect(text(into)).toBe('DF-h');
        // Past the end reads nothing; the gap reads as zeros.
        expect(fs.read(stream, into, 0, 4, far + 4)).toBe(0);
        expect(fs.read(stream, into, 0, 4, 3 * GiB)).toBe(4);
        expect([...into]).toEqual([0, 0, 0, 0]);

        // The loader's 64-bit `_fd_seek` may reach the stream as a bigint.
        const ops = stream.stream_ops;
        expect(ops.llseek(stream, 2n ** 31n + 1n, SEEK_SET)).toBe(2 ** 31 + 1);
        expect(ops.llseek({...stream, position: far}, -(2n ** 32n), SEEK_CUR)).toBe(far - 2 ** 32);
        expect(ops.llseek(stream, 2n ** 32n, SEEK_END)).toBe(far + 4 + 2 ** 32);
        expect(errnoOf(() => fs.llseek(stream, -1, SEEK_SET))).toBe(28);
        expect(errnoOf(() => ops.llseek(stream, 2n ** 60n, SEEK_SET))).toBe(28);
        expect(errnoOf(() => ops.llseek(stream, 0n, 3))).toBe(28);

        fs.ftruncate(stream.fd, 6);
        expect(handle.size).toBe(6);
        expect(fs.stat('/store/output.pdf').size).toBe(6);
        fs.close(stream);

        expect(output.commit()).toBe(6);
        expect(handle.closed).toBe(true);
        expect(handle.flushes).toBe(1);
        expect(text(handle.content())).toBe('%PDF-h');
        // Committed output stays.
        output.discard();
        expect(text(handle.content())).toBe('%PDF-h');
        expect(output.storageError()).toBeNull();
    });

    it.each([
        {name: 'a QuotaExceededError', shortWrites: false, message: "The browser's storage is full"},
        {name: 'a short write', shortWrites: true, message: 'Stored 8 of 16 bytes'},
    ])(
        'fails the write with ENOSPC on $name, keeps the store error, and discards to an empty closed file',
        async ({shortWrites, message}) => {
            const fs = await createQpdfFileSystem();
            const handle = Object.assign(new SparseSyncAccessHandle(), {quota: 8, shortWrites});
            const telemetry = new WasmJobCollector();
            const output = mountQpdfFileOutput(fs, handle, '/store', 'output.pdf', telemetry);
            const stream = fs.open('/store/output.pdf', 'w');

            expect(errnoOf(() => fs.write(stream, new Uint8Array(16).fill(1), 0, 16))).toBe(51);
            const bytes = shortWrites ? 8 : 0;
            expect(telemetry.summary().io).toMatchObject({
                hostWriteCalls: 1,
                hostWriteBytes: bytes,
                physicalWriteCalls: 1,
                physicalWriteBytes: bytes,
            });
            expect(fs.stat('/store/output.pdf').size).toBe(0);
            expect(fs.llseek(stream, 0, SEEK_END)).toBe(0);
            expect(handle.size).toBe(shortWrites ? 8 : 0);
            const storageError = output.storageError() as DOMException;
            expect(storageError.name).toBe('QuotaExceededError');
            expect(storageError.message).toContain(message);

            output.discard();
            expect(handle.size).toBe(0);
            expect(handle.closed).toBe(true);
            // Discarding again does nothing.
            output.discard();
        },
    );

    it('fails a truncation past the quota with ENOSPC and another store failure with EIO', async () => {
        const fs = await createQpdfFileSystem();
        const handle = Object.assign(new SparseSyncAccessHandle(), {quota: 8});
        const output = mountQpdfFileOutput(fs, handle, '/store', 'output.pdf');
        const stream = fs.open('/store/output.pdf', 'w');
        expect(errnoOf(() => fs.ftruncate(stream.fd, 64))).toBe(51);
        expect((output.storageError() as DOMException).name).toBe('QuotaExceededError');

        const otherHandle = Object.assign(new SparseSyncAccessHandle(), {failWrite: new TypeError('detached')});
        const otherFs = await createQpdfFileSystem();
        const other = mountQpdfFileOutput(otherFs, otherHandle, '/store', 'output.pdf');
        const otherStream = otherFs.open('/store/output.pdf', 'w');
        expect(errnoOf(() => otherFs.write(otherStream, new Uint8Array(4), 0, 4))).toBe(29);
        expect(other.storageError()).toBeNull();
        expect(() => other.commit()).toThrow(TypeError);
        expect(otherHandle.size).toBe(0);
        output.discard();
        expect(handle.closed && otherHandle.closed).toBe(true);
    });

    it('empties and closes the file when the commit flush fails', async () => {
        const fs = await createQpdfFileSystem();
        const handle = new SparseSyncAccessHandle();
        const output = mountQpdfFileOutput(fs, handle, '/store', 'output.pdf');
        const stream = fs.open('/store/output.pdf', 'w');
        fs.write(stream, latin1('%PDF-partial'), 0, 12);
        fs.close(stream);
        handle.failFlush = true;

        expect(() => output.commit()).toThrow(expect.objectContaining({name: 'QuotaExceededError'}));
        expect(handle.size).toBe(0);
        expect(handle.closed).toBe(true);
    });

    it('closes the handle when the mount itself fails', async () => {
        const fs = await createQpdfFileSystem();
        const first = new SparseSyncAccessHandle();
        mountQpdfFileOutput(fs, first, '/store', 'output.pdf');
        const second = new SparseSyncAccessHandle();
        expect(() => mountQpdfFileOutput(fs, second, '/store', 'output.pdf')).toThrow();
        expect(second.closed).toBe(true);
        expect(first.closed).toBe(false);
    });
});

/**
 * Desktop's sparse single-page PDF (`desktopQpdfWasm.test.ts`): `gapBytes` of zeros after the header, which qpdf
 * seeks over by its cross-reference, then a page whose one content stream holds `streamBytes`.
 */
function createSparsePdf(gapBytes: number, streamBytes: number) {
    const segments: {at: number; bytes: Uint8Array}[] = [];
    const offsets: number[] = [];
    let position = 0;
    const put = (chunk: string) => {
        segments.push({at: position, bytes: latin1(chunk)});
        position += chunk.length;
    };
    put('%PDF-1.7\n%\xE2\xE3\xCF\xD3\n');
    position += gapBytes;
    put('\n');
    offsets[1] = position;
    put('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n');
    offsets[2] = position;
    put('2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n');
    offsets[3] = position;
    put('3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Contents 4 0 R >>\nendobj\n');
    offsets[4] = position;
    put(`4 0 obj\n<< /Length ${streamBytes} >>\nstream\n`);
    position += streamBytes;
    put('\nendstream\nendobj\n');
    const xrefAt = position;
    put(
        `xref\n0 5\n0000000000 65535 f \n${offsets
            .slice(1)
            .map((offset) => `${String(offset).padStart(10, '0')} 00000 n \n`)
            .join('')}trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n${xrefAt}\n%%EOF\n`,
    );
    return new SparseBlob(position, segments);
}

/**
 * A PDF whose pages each carry a `/<prefix><n> BMC EMC` marker; `split` gives each page a Contents array of two
 * streams, as split-pages' graphics-state wrappers do, and `catalogMarker` stamps the catalog.
 */
async function createMarkedPdf(prefix: string, pageCount: number, options: {split?: boolean; catalogMarker?: string} = {}) {
    const document = await PDFDocument.create();
    for (let page = 1; page <= pageCount; page += 1) {
        const leaf = document.addPage([200, 200]);
        const streams = options.split ? ['q 1 0 0 1 0 0 cm', `/${prefix}${page} BMC EMC Q`] : [`/${prefix}${page} BMC EMC`];
        const refs = streams.map((content) => document.context.register(document.context.flateStream(content)));
        leaf.node.set(PDFName.of('Contents'), options.split ? document.context.obj(refs) : refs[0]!);
    }
    if (options.catalogMarker) {
        document.catalog.set(PDFName.of('EvbMarker'), PDFString.of(options.catalogMarker));
    }
    return document.save({useObjectStreams: false});
}

/** Each page's content markers, and whether its Contents is one stream. */
async function readMarkedPages(bytes: Uint8Array) {
    const document = await PDFDocument.load(bytes);
    return {
        catalogMarker: document.catalog.lookupMaybe(PDFName.of('EvbMarker'), PDFString)?.decodeText() ?? null,
        pages: document.getPages().map((page) => {
            const contents = page.node.Contents();
            if (!(contents instanceof PDFStream)) {
                return {singleStream: false, markers: []};
            }
            const decoded = contents instanceof PDFRawStream ? decodePDFRawStream(contents).decode() : contents.getContents();
            return {singleStream: true, markers: text(decoded).match(/\/[PS]\d+/gu) ?? []};
        }),
    };
}

interface ITestQpdfModule {
    FS: IEmscriptenFs;
    callMain(args: string[]): number;
}

type TTestQpdfFactory = (options: {
    instantiateWasm: (
        imports: WebAssembly.Imports,
        receive: (instance: WebAssembly.Instance, module: WebAssembly.Module) => void,
    ) => object;
}) => Promise<ITestQpdfModule>;

interface IPostedReply {
    id: number;
    ok: boolean;
    data: {exitCode: number; stdout: string; stderr: string; output?: Uint8Array | null; outputLength?: number | null};
    error: string;
    memory?: import('@contracts/wasmLinearMemory').IWasmLinearMemorySample;
    errorEnvelope?: {code: string; message: string};
}

// The pinned qpdf engine in its worker, run in this process: Blob inputs are read by range through
// `FileReaderSync`, and a store file is a sparse `FileSystemSyncAccessHandle` behind `navigator.storage`.
describe('browser qpdf engine worker', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
        vi.doUnmock(`https://viewer.test${browserWasmPath('evb-qpdf.mjs')}`);
    });

    async function startEngine(wrapFactory?: (factory: TTestQpdfFactory) => TTestQpdfFactory) {
        vi.resetModules();
        vi.doMock(`https://viewer.test${browserWasmPath('evb-qpdf.mjs')}`, async () => {
            const {default: factory} = (await import(/* @vite-ignore */ qpdfMjsUrl)) as {default: TTestQpdfFactory};
            return {default: wrapFactory?.(factory) ?? factory};
        });
        let listener: ((event: MessageEvent<unknown>) => Promise<void>) | undefined;
        const posted: IPostedReply[] = [];
        const onPost: {current: ((message: IPostedReply) => void) | null} = {current: null};
        vi.stubGlobal('self', {
            location: {href: 'https://viewer.test/workspace'},
            addEventListener: (_type: string, handler: typeof listener) => {
                listener = handler;
            },
            postMessage: (message: IPostedReply) => {
                posted.push(message);
                onPost.current?.(message);
            },
        });
        vi.stubGlobal('fetch', async () => new Response(qpdfWasm.slice(), {headers: {'content-type': 'application/wasm'}}));
        stubFileReaderSync();
        const files = stubOriginPrivateFileSystem();
        await import('@app/platform/browser-api/browserQpdfEngine.worker');
        const qpdfListener = listener!;
        let nextId = 1;
        const run = async (payload: Record<string, unknown>) => {
            await qpdfListener({data: {id: nextId++, type: 'run', payload}} as MessageEvent<unknown>);
            return posted.at(-1)!;
        };
        return {run, files, qpdfListener, onPost};
    }

    const interleaveRuns = [
        {source: 'primary', firstPage: 1, lastPage: 1},
        {source: 'secondary', firstPage: 2, lastPage: 3},
        {source: 'primary', firstPage: 2, lastPage: 2},
        {source: 'secondary', firstPage: 4, lastPage: 4},
    ];
    const interleavedPages = [['/P1'], ['/S2'], ['/S3'], ['/P2'], ['/S4']].map((markers) => ({singleStream: true, markers}));

    it.each(['instantiate rejection', 'receiver throw'])('reports a startup failure on a %s and runs the next request', async (mode) => {
        const input = await createMarkedPdf('P', 2);
        const fault = new Error(`Injected ${mode}`);
        const seen: WebAssembly.Instance[] = [];
        const {run} = await startEngine((realFactory) => {
            let first = true;
            return (options) => {
                const throwInReceiver = first && mode === 'receiver throw';
                first = false;
                return realFactory({
                    ...options,
                    instantiateWasm(imports, receive) {
                        return options.instantiateWasm(imports, (instance, compiled) => {
                            seen.push(instance);
                            if (throwInReceiver) {
                                throw fault;
                            }
                            receive(instance, compiled);
                        });
                    },
                });
            };
        });
        const instantiate = vi.spyOn(WebAssembly, 'instantiate');
        if (mode === 'instantiate rejection') {
            instantiate.mockRejectedValueOnce(fault);
        }

        try {
            // There is no client timer here. The worker must reply even while the factory stays pending.
            expect(await run({command: 'page-count', input: input.slice()})).toMatchObject({
                id: 1,
                ok: false,
                errorEnvelope: {code: 'qpdf-engine-unavailable', message: fault.message},
            });
            expect(await run({command: 'page-count', input: input.slice()})).toMatchObject({
                id: 2,
                ok: true,
                data: {exitCode: 0, stdout: '2\n'},
            });
            expect(instantiate).toHaveBeenCalledTimes(2);
            expect(seen).toHaveLength(mode === 'receiver throw' ? 2 : 1);
            expect(new Set(seen).size).toBe(seen.length);
        } finally {
            instantiate.mockRestore();
        }
    });

    it('interleaves page runs of two PDFs with coalesced contents and the primary catalog, from bytes or Blobs', async () => {
        const primary = await createMarkedPdf('P', 2, {split: true, catalogMarker: 'preserved split'});
        const secondary = await createMarkedPdf('S', 4, {catalogMarker: 'rasterized'});
        expect((await readMarkedPages(primary)).pages[0]).toEqual({singleStream: false, markers: []});
        const {run, files} = await startEngine();

        const fromBytes = await run({
            command: 'compact-interleave',
            primaryInput: primary.slice(),
            secondaryInput: secondary.slice(),
            runs: interleaveRuns,
        });
        expect(fromBytes.ok).toBe(true);
        expect(fromBytes.data.exitCode).toBe(0);
        expect(fromBytes.memory).toMatchObject({scope: 'qpdf', generation: 1, retainedLinearBytes: 0});
        expect(fromBytes.memory?.peakLinearBytes).toBeGreaterThan(0);
        expect(await readMarkedPages(fromBytes.data.output!)).toEqual({catalogMarker: 'preserved split', pages: interleavedPages});

        // Blob inputs mounted side by side, written to a store file.
        const fromBlobs = await run({
            command: 'compact-interleave',
            primaryInput: new SyncReadableBlob(primary),
            secondaryInput: new SyncReadableBlob(secondary),
            runs: interleaveRuns,
            outputFile: 'scratch/compact.pdf',
        });
        expect(fromBlobs.ok).toBe(true);
        expect(fromBlobs.memory).toMatchObject({scope: 'qpdf', generation: 2, retainedLinearBytes: 0});
        expect(fromBlobs.memory?.peakLinearBytes).toBeGreaterThan(0);
        expect(fromBlobs.data).toMatchObject({exitCode: 0, outputLength: expect.any(Number)});
        expect(fromBlobs.data).not.toHaveProperty('output');
        const file = files.get('compact.pdf')!;
        expect(file.locked).toBe(false);
        expect(file.handle.size).toBe(fromBlobs.data.outputLength);
        expect(await readMarkedPages(file.handle.content())).toEqual({catalogMarker: 'preserved split', pages: interleavedPages});
    });

    it('fails a run past the input as qpdf does and leaves the store file empty and unlocked', async () => {
        const primary = await createMarkedPdf('P', 2, {split: true});
        const secondary = await createMarkedPdf('S', 4);
        const {run, files} = await startEngine();

        const reply = await run({
            command: 'compact-interleave',
            primaryInput: primary,
            secondaryInput: secondary,
            runs: [{source: 'secondary', firstPage: 3, lastPage: 9}],
            outputFile: 'scratch/compact.pdf',
        });
        expect(reply.ok).toBe(true);
        expect(reply.data.exitCode).toBe(2);
        expect(reply.memory).toMatchObject({scope: 'qpdf', generation: 1, retainedLinearBytes: 0});
        expect(reply.memory?.peakLinearBytes).toBeGreaterThan(0);
        expect(reply.data.outputLength).toBeNull();
        expect(reply.data.stderr).toContain('/work/secondary.pdf');
        expect(files.get('compact.pdf')).toMatchObject({locked: false, handle: {size: 0, closed: true}});
    });

    it('refuses an invalid interleave request before running qpdf', async () => {
        const {run} = await startEngine();
        const reply = await run({
            command: 'compact-interleave',
            primaryInput: latin1('%PDF'),
            secondaryInput: latin1('%PDF'),
            runs: [{source: 'secondary', firstPage: 2, lastPage: 1}],
        });
        expect(reply).toEqual({id: expect.any(Number), ok: false, error: 'Invalid browser qpdf engine request'});
    });

    // `check` reads the whole file, so it is admitted the same way but too slow here past 2 GiB.
    it('reads a Blob past 2 GiB by range for page-count, and rewrites it into a store file', async () => {
        const sparse = createSparsePdf(2 * GiB + 300 * 1024 ** 2, 8);
        expect(sparse.size).toBeGreaterThan(2 ** 31);
        const {run, files} = await startEngine();

        expect((await run({command: 'page-count', input: sparse})).data).toMatchObject({exitCode: 0, stdout: '1\n'});

        const rewritten = await run({command: 'rewrite', input: sparse, outputFile: 'scratch/rewrite.pdf'});
        expect(rewritten.ok).toBe(true);
        expect(rewritten.data.exitCode).toBe(0);
        const file = files.get('rewrite.pdf')!;
        expect(file.locked).toBe(false);
        expect(file.handle.size).toBe(rewritten.data.outputLength);
        // The gap is gone: the rewrite holds the one page.
        expect(file.handle.size).toBeLessThan(4096);
        expect((await PDFDocument.load(file.handle.content())).getPageCount()).toBe(1);
    });

    it('keeps 32 independent 64 KiB read-through blocks per Blob with exact cross-block and far-offset bytes', async () => {
        const blockSize = 64 * 1024;
        const far = 2 * GiB + blockSize;
        const denseBytes = new Uint8Array(33 * blockSize);
        denseBytes.set([10, 20, 30], blockSize - 1);
        const dense = new SyncReadableBlob(denseBytes);
        const sparse = new SparseBlob(far + blockSize, [{at: far + 19, bytes: Uint8Array.of(42)}]);
        const denseSlices = vi.spyOn(dense, 'slice');
        const sparseSlices = vi.spyOn(sparse, 'slice');

        const {run} = await startEngine((factory) => async (options) => {
            const engine = await factory(options);
            return {
                ...engine,
                callMain() {
                    const {FS: fs} = engine;
                    const primary = fs.open('/work/input.pdf', 'r');
                    const secondary = fs.open('/work/secondary.pdf', 'r');
                    const crossBlock = new Uint8Array(3);
                    expect(fs.read(primary, crossBlock, 0, 3, blockSize - 1)).toBe(3);
                    expect([...crossBlock]).toEqual([10, 20, 30]);

                    // Touch every dense block from 0 through 31, then independently fill the sparse cache.
                    const one = new Uint8Array(1);
                    for (let index = 2; index < 32; index += 1) {
                        expect(fs.read(primary, one, 0, 1, index * blockSize)).toBe(1);
                    }
                    for (let index = 0; index < 31; index += 1) {
                        expect(fs.read(secondary, one, 0, 1, index * blockSize)).toBe(1);
                    }
                    expect(fs.read(secondary, one, 0, 1, far + 19)).toBe(1);
                    expect([...one]).toEqual([42]);
                    expect(fs.read(primary, one, 0, 1, blockSize - 1)).toBe(1);
                    expect([...one]).toEqual([10]);
                    expect(denseSlices).toHaveBeenCalledTimes(32);
                    expect(sparseSlices).toHaveBeenCalledTimes(32);

                    // Access to block 0 refreshed it, so filling block 32 evicts block 1.
                    expect(fs.read(primary, one, 0, 1, 32 * blockSize)).toBe(1);
                    expect(fs.read(primary, one, 0, 1, blockSize - 1)).toBe(1);
                    expect(fs.read(primary, one, 0, 1, blockSize)).toBe(1);
                    expect([...one]).toEqual([20]);
                    expect(fs.read(secondary, one, 0, 1, far + 19)).toBe(1);
                    expect([...one]).toEqual([42]);
                    expect(denseSlices).toHaveBeenCalledTimes(34);
                    expect(denseSlices).toHaveBeenLastCalledWith(blockSize, 2 * blockSize);
                    expect(sparseSlices).toHaveBeenCalledTimes(32);
                    expect(sparseSlices).toHaveBeenLastCalledWith(far, far + blockSize);
                    expect([...denseSlices.mock.calls, ...sparseSlices.mock.calls].every(([from, to]) => to! - from! === blockSize)).toBe(
                        true,
                    );
                    fs.close(primary);
                    fs.close(secondary);
                    // These are range-source probes rather than PDFs. The real qpdf commands are tested separately.
                    return 2;
                },
            };
        });
        const reply = await run({
            command: 'compact-interleave',
            primaryInput: dense,
            secondaryInput: sparse,
            runs: interleaveRuns,
            outputFile: 'scratch/cache-probe.pdf',
        });
        expect(reply, reply.error).toMatchObject({ok: true, data: {exitCode: 2}});
    });

    it('uses bounded direct slices for large Blob reads past 2 GiB and stops at EOF', async () => {
        const blockSize = 64 * 1024;
        const far = 2 * GiB + 7;
        const length = 5 * blockSize + 19;
        const bytes = Uint8Array.from({length}, (_, index) => index % 251);
        const input = new SparseBlob(far + length, [{at: far, bytes}]);
        const slices = vi.spyOn(input, 'slice');
        const {run} = await startEngine((factory) => async (options) => {
            const engine = await factory(options);
            return {
                ...engine,
                callMain() {
                    const {FS: fs} = engine;
                    const stream = fs.open('/work/input.pdf', 'r');
                    const output = new Uint8Array(length + 1);
                    expect(fs.read(stream, output, 0, output.length, far)).toBe(length);
                    expect(fs.read(stream, output, length, 1, far + length)).toBe(0);
                    expect(output.subarray(0, length)).toEqual(bytes);
                    expect(slices.mock.calls).toEqual([
                        [far, far + 4 * blockSize],
                        [far + 4 * blockSize, far + length],
                    ]);
                    fs.close(stream);
                    return 2;
                },
            };
        });
        const reply = await run({command: 'check', input});
        expect(reply, reply.error).toMatchObject({ok: true, data: {exitCode: 2}});
    });

    it('delivers a failed cache fill as guest EIO and can read the Blob on the next request', async () => {
        const input = new SyncReadableBlob(await createMarkedPdf('P', 2));
        const slice = vi.spyOn(input, 'slice').mockImplementationOnce(() => {
            throw new DOMException('Blob became unreadable', 'NotReadableError');
        });
        let guestErrno: number | undefined;
        const {run} = await startEngine((factory) => async (options) => {
            const engine = await factory(options);
            return {
                ...engine,
                callMain(args) {
                    if (slice.mock.calls.length === 0) {
                        const stream = engine.FS.open('/work/input.pdf', 'r');
                        guestErrno = errnoOf(() => engine.FS.read(stream, new Uint8Array(1), 0, 1));
                        engine.FS.close(stream);
                        return 2;
                    }
                    return engine.callMain(args);
                },
            };
        });
        expect(await run({command: 'page-count', input})).toMatchObject({ok: true, data: {exitCode: 2}});
        expect(guestErrno).toBe(29);
        expect(await run({command: 'page-count', input})).toMatchObject({ok: true, data: {exitCode: 0, stdout: '2\n'}});
    });

    it('fails a single stream past 2 GiB closed with too-large and leaves no partial output', async () => {
        const sparse = createSparsePdf(0, 2_254_857_830);
        const {run, files} = await startEngine();

        const reply = await run({command: 'rewrite', input: sparse, outputFile: 'scratch/too-large.pdf'});
        expect(reply.ok).toBe(false);
        expect(reply.errorEnvelope?.code).toBe('too-large');
        expect(reply.error).toMatch(/single-stream or memory limits: .*error decoding stream data for object 4 0/u);
        expect(files.get('too-large.pdf')).toMatchObject({locked: false, handle: {size: 0, closed: true}});
    });

    it('reports a full store as a storage failure and leaves the file empty and unlocked', async () => {
        const primary = await createMarkedPdf('P', 2, {split: true});
        const secondary = await createMarkedPdf('S', 4);
        const {run, files} = await startEngine();
        // A first run creates the file; the store then has room for 64 bytes of it.
        await run({command: 'rewrite', input: primary.slice(), outputFile: 'scratch/full.pdf'});
        files.get('full.pdf')!.handle.quota = 64;

        const reply = await run({
            command: 'compact-interleave',
            primaryInput: primary,
            secondaryInput: secondary,
            runs: interleaveRuns,
            outputFile: 'scratch/full.pdf',
        });
        expect(reply.ok).toBe(false);
        expect(reply.errorEnvelope?.code).toBe('qpdf-storage-full');
        expect(reply.error).toContain('storage is full');
        expect(files.get('full.pdf')).toMatchObject({locked: false, handle: {size: 0, closed: true}});
    });

    it.each(['flush', 'close'])('refuses publication after an OPFS %s failure and reuses the released stage', async (operation) => {
        const input = new SyncReadableBlob(await createMarkedPdf('P', 1));
        const {run, files} = await startEngine();
        const outputFile = 'scratch/output.pdf';
        await run({command: 'rewrite', input, outputFile: 'scratch/destination.pdf'});
        const destination = files.get('destination.pdf')!.handle.content();
        expect(destination.byteLength).toBeGreaterThan(0);
        await run({command: 'rewrite', input, outputFile});
        const stage = files.get('output.pdf')!;
        if (operation === 'flush') {
            stage.handle.failFlush = true;
        } else {
            stage.handle.failClose = true;
        }

        const reply = await run({command: 'rewrite', input, outputFile});
        expect(reply).toMatchObject({
            ok: false,
            errorEnvelope: {code: operation === 'flush' ? 'qpdf-storage-full' : 'qpdf-engine-failed'},
        });
        expect(reply.data).toBeUndefined();
        expect(stage).toMatchObject({locked: false, handle: {size: 0, closed: true}});
        expect(files.get('destination.pdf')!.handle.content()).toEqual(destination);

        stage.handle.failFlush = false;
        const retry = await run({command: 'rewrite', input, outputFile});
        expect(retry).toMatchObject({ok: true, data: {exitCode: 0, outputLength: stage.handle.size}});
        expect(stage.locked).toBe(false);
        expect((await PDFDocument.load(stage.handle.content())).getPageCount()).toBe(1);
    });

    it('fails when another context holds the store file, leaving it to its owner', async () => {
        const primary = await createMarkedPdf('P', 1);
        const {run, files} = await startEngine();
        await run({command: 'rewrite', input: primary.slice(), outputFile: 'scratch/held.pdf'});
        const held = files.get('held.pdf')!;
        const size = held.handle.size;
        held.locked = true;

        const reply = await run({command: 'rewrite', input: primary.slice(), outputFile: 'scratch/held.pdf'});
        expect(reply.ok).toBe(false);
        expect(reply.errorEnvelope?.code).toBe('qpdf-engine-failed');
        expect(held.handle.size).toBe(size);
    });

    describe('through the engine client', () => {
        /** A Worker whose messages reach the in-process engine, or that never answers when `hang` is set. */
        async function startClient(options: {hang?: boolean} = {}) {
            const engine = await startEngine();
            const workers: {terminated: boolean}[] = [];
            class InProcessQpdfWorker extends EventTarget {
                public terminated = false;

                public constructor() {
                    super();
                    workers.push(this);
                    engine.onPost.current = (message) => {
                        if (!this.terminated) {
                            this.dispatchEvent(new MessageEvent('message', {data: message}));
                        }
                    };
                }

                public postMessage(message: unknown) {
                    if (!options.hang) {
                        queueMicrotask(() => void engine.qpdfListener({data: message} as MessageEvent<unknown>));
                    }
                }

                public terminate() {
                    this.terminated = true;
                }
            }
            vi.stubGlobal('window', {});
            vi.stubGlobal('Worker', InProcessQpdfWorker);
            const client = await import('@app/platform/browser-api/browserQpdfEngineClient');
            return {...engine, client, workers};
        }

        it('records qpdf binding, range reads and OPFS writes on the owner ring', async () => {
            const source = await createMarkedPdf('P', 2, {split: true});
            const {client} = await startClient();
            const {wasmJobTelemetryRing} = await import('@wasm-runtime/wasmJobTelemetry');
            wasmJobTelemetryRing.clear();

            const result = await client.runBrowserQpdfCommand('rewrite', new SyncReadableBlob(source), {
                outputFile: 'scratch/telemetry.pdf',
            });
            expect(result.exitCode).toBe(0);
            expect(result).not.toHaveProperty('telemetry');
            const [record] = wasmJobTelemetryRing.snapshot();
            expect(wasmJobTelemetryRing.snapshot()).toHaveLength(1);
            expect(record).toMatchObject({
                engine: 'qpdf',
                host: 'browser',
                outcome: 'ok',
                trap: null,
                phases: {
                    queueMs: expect.any(Number),
                    compileReadyMs: expect.any(Number),
                    instantiateMs: expect.any(Number),
                    executeMs: expect.any(Number),
                    releaseMs: expect.any(Number),
                },
            });
            expect(record?.io?.hostReadCalls).toBeGreaterThan(0);
            expect(record?.io?.physicalReadBytes).toBeGreaterThan(0);
            expect(record?.io?.hostWriteCalls).toBeGreaterThan(0);
            expect(record?.io?.physicalWriteBytes).toBeGreaterThanOrEqual(result.output!.size);
            expect(JSON.stringify(record)).not.toContain('telemetry.pdf');
        });

        it('returns the interleaved store file as a File, or bytes without outputFile', async () => {
            const primary = await createMarkedPdf('P', 2, {split: true, catalogMarker: 'preserved split'});
            const secondary = await createMarkedPdf('S', 4);
            const {client, files} = await startClient();
            const runs = interleaveRuns as Parameters<typeof client.runBrowserQpdfCompactInterleave>[2];

            const asFile = await client.runBrowserQpdfCompactInterleave(
                new SyncReadableBlob(primary),
                new SyncReadableBlob(secondary),
                runs,
                {
                    outputFile: 'scratch/compact.pdf',
                },
            );
            expect(asFile.exitCode).toBe(0);
            expect(asFile.output).toBeInstanceOf(File);
            expect(asFile.output!.size).toBe(files.get('compact.pdf')!.handle.size);
            expect(await readMarkedPages(new Uint8Array(await asFile.output!.arrayBuffer()))).toEqual({
                catalogMarker: 'preserved split',
                pages: interleavedPages,
            });

            const asBytes = await client.runBrowserQpdfCompactInterleave(primary.slice(), secondary.slice(), runs);
            expect(await readMarkedPages(asBytes.output!)).toEqual({catalogMarker: 'preserved split', pages: interleavedPages});
        });

        it('rejects a full store as QuotaExceededError', async () => {
            const primary = await createMarkedPdf('P', 2, {split: true});
            const {client, files} = await startClient();
            await client.runBrowserQpdfCommand('rewrite', primary.slice(), {outputFile: 'scratch/full.pdf'});
            files.get('full.pdf')!.handle.quota = 64;

            await expect(client.runBrowserQpdfCommand('rewrite', primary.slice(), {outputFile: 'scratch/full.pdf'})).rejects.toMatchObject({
                name: 'QuotaExceededError',
            });
        });

        it('ends the engine, which releases the store file, when the caller cancels or the command times out', async () => {
            const primary = await createMarkedPdf('P', 1);
            const {client, workers} = await startClient({hang: true});
            const controller = new AbortController();
            const canceled = client.runBrowserQpdfCompactInterleave(
                primary.slice(),
                primary.slice(),
                [{source: 'primary', firstPage: 1, lastPage: 1}],
                {
                    outputFile: 'scratch/canceled.pdf',
                    signal: controller.signal,
                },
            );
            await vi.waitFor(() => expect(workers).toHaveLength(1));
            controller.abort();
            await expect(canceled).rejects.toMatchObject({name: 'AbortError'});
            expect(workers[0]!.terminated).toBe(true);

            const timedOut = client.runBrowserQpdfCommand('rewrite', primary.slice(), {outputFile: 'scratch/timeout.pdf', timeoutMs: 20});
            await expect(timedOut).rejects.toBeInstanceOf(client.BrowserQpdfEngineTimeoutError);
            expect(workers).toHaveLength(2);
            expect(workers[1]!.terminated).toBe(true);
        });
    });
});
