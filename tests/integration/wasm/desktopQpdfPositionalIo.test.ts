import {link, mkdtemp, readFile, readdir, rm, stat, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {build} from 'esbuild';
import {PDFDocument} from 'pdf-lib';
import {afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi} from 'vitest';
import {runDesktopQpdfWasm, shutdownQpdfWasmWorkers} from '@electron/native-tools/qpdfWasmWorkerClient';
import {
    executeDesktopQpdfCommand,
    loadQpdfModuleFactory,
    type IExecuteDesktopQpdfOptions,
    type TQpdfEmscriptenFactory,
} from '@node-runtime/qpdfWasmRunner';
import {QPDF_FS_ERRNO, type IQpdfEmscriptenFs, type IQpdfFileStream} from '@pdf-core/qpdfPositionalFileSystem';
import {createPdfPageOpsWasmRunner, executeDesktopPageOpsRequest} from '@node-runtime/pdfPageOpsWasmRunner';
import {readExtentWitness, type IAppendExtentManifest, type IExtentSegment} from '@node-runtime/pdfAppendExtents';
import {createMultiPagePdf} from '../pdfPageOpsWasmFixture';
import {writeQpdfRangeFixture} from '../qpdfRangeFixture';
import {loadStagedWasmFixture, resolvePinnedWasmGlue} from '../stagedWasmFixture';

type TPositionedIo = (fd: number, buffer: Uint8Array, offset: number, length: number, position: number) => number;

const host = vi.hoisted(() => ({
    read: vi.fn<TPositionedIo>(),
    write: vi.fn<TPositionedIo>(),
    sync: vi.fn<(fd: number) => void>(),
    close: vi.fn<(fd: number) => void>(),
    workerPath: '',
    onWorkerReply: vi.fn<(reply: unknown) => void>(),
}));

vi.mock('node:fs', async (importOriginal) => {
    const fs = await importOriginal<typeof import('node:fs')>();
    return {...fs, readSync: host.read, writeSync: host.write, fsyncSync: host.sync, closeSync: host.close};
});
vi.mock('@electron/utils/workerTask', async (importOriginal) => {
    const real = await importOriginal<typeof import('@electron/utils/workerTask')>();
    return {
        ...real,
        resolveUnpackedWorkerPath: (dir: string, name: string) => host.workerPath || real.resolveUnpackedWorkerPath(dir, name),
    };
});
vi.mock('node:worker_threads', async (importOriginal) => {
    const real = await importOriginal<typeof import('node:worker_threads')>();
    return {
        ...real,
        Worker: class extends real.Worker {
            constructor(...args: ConstructorParameters<typeof real.Worker>) {
                super(...args);
                // Observe completion of the real worker before the client's reply handler can rename the stage.
                this.prependOnceListener('message', (reply: unknown) => host.onWorkerReply(reply));
            }
        },
    };
});

interface IGuestFs extends IQpdfEmscriptenFs {
    open(path: string, flags: string): IQpdfFileStream;
    close(stream: IQpdfFileStream): void;
    read(stream: IQpdfFileStream, buffer: Uint8Array, offset: number, length: number, position: number): number;
    write(stream: IQpdfFileStream, buffer: Uint8Array, offset: number, length: number, position: number): number;
    stat(path: string): {size: number};
}

describe('Desktop qpdf positional I/O with the pinned guest', () => {
    const fs = vi.importActual<typeof import('node:fs')>('node:fs');
    const existingDestination = 'Previously published PDF';
    let root: string;
    let inputPath: string;
    let outputPath: string;
    let stagePath: string;
    let factory: TQpdfEmscriptenFactory;
    let wasm: ReturnType<typeof loadStagedWasmFixture>;

    beforeAll(async () => {
        wasm = loadStagedWasmFixture('public/wasm/evb-qpdf.wasm');
        factory = await loadQpdfModuleFactory(resolvePinnedWasmGlue('public/wasm/evb-qpdf.mjs'));
    });

    beforeEach(async () => {
        const real = await fs;
        host.read.mockReset().mockImplementation(real.readSync);
        host.write.mockReset().mockImplementation(real.writeSync);
        host.sync.mockReset().mockImplementation(real.fsyncSync);
        host.close.mockReset().mockImplementation(real.closeSync);
        root = await mkdtemp(join(tmpdir(), 'evb-qpdf-positional-'));
        inputPath = join(root, 'input.pdf');
        outputPath = join(root, 'destination.pdf');
        stagePath = join(root, 'stage.pdf');
        await createMultiPagePdf(inputPath, 2);
        await writeFile(outputPath, existingDestination);
    });

    afterEach(async () => {
        await rm(root, {recursive: true, force: true});
    });

    afterAll(async () => {
        await shutdownQpdfWasmWorkers();
    });

    function rewrite(prepareGuest?: (guest: IGuestFs) => void, options: IExecuteDesktopQpdfOptions = {}) {
        const observedFactory: TQpdfEmscriptenFactory = async (factoryOptions) => {
            const instance = await factory(factoryOptions);
            return {
                FS: instance.FS,
                callMain(args) {
                    prepareGuest?.(instance.FS as IGuestFs);
                    return instance.callMain(args);
                },
            };
        };
        return executeDesktopQpdfCommand(
            wasm.module,
            observedFactory,
            {command: 'rewrite', inputPath, outputPath},
            {
                stagedOutputPath: stagePath,
                allowedExitCodes: [0, 3],
                ...options,
            },
        );
    }

    async function expectPages(path: string) {
        const document = await PDFDocument.load(await readFile(path));
        expect(document.getPageCount()).toBe(2);
    }

    async function expectUnpublished() {
        expect(await readFile(outputPath, 'utf8')).toBe(existingDestination);
        expect(await readdir(root)).toEqual(['destination.pdf', 'input.pdf']);
    }

    it('truncates the precreated output slot through the real qpdf fopen and seals a deferred stage', async () => {
        const stale = Uint8Array.of(0x7f, 0x42);
        const far = 2 ** 32 + 17;
        const result = await rewrite(
            (guest) => {
                expect(guest.stat('/out/0.pdf').size).toBe(0);
                const stream = guest.open('/out/0.pdf', 'r+');
                expect(guest.write(stream, stale, 0, stale.length, far)).toBe(stale.length);
                expect(guest.stat('/out/0.pdf').size).toBe(far + stale.length);
                const tail = new Uint8Array(2);
                expect(guest.read(stream, tail, 0, tail.length, far)).toBe(tail.length);
                expect(tail).toEqual(stale);
                guest.close(stream);
            },
            {deferPublish: true},
        );

        expect(result.exitCode).toBe(0);
        const stage = await readFile(stagePath);
        expect(stage.byteLength).toBeLessThan(4096);
        await expectPages(stagePath);
        expect(await readFile(outputPath, 'utf8')).toBe(existingDestination);
    });

    it('returns the early cached read count, bypasses reads at declared EOF, and exposes a cache fill failure as guest EIO', async () => {
        const real = await fs;
        const {size} = real.statSync(inputPath);
        await expect(
            rewrite((guest) => {
                const stream = guest.open('/in/0.pdf', 'r');
                const bytes = new Uint8Array(6).fill(0xff);
                host.read
                    .mockImplementationOnce((fd, buffer, offset, _length, position) => real.readSync(fd, buffer, offset, 2, position))
                    .mockReturnValueOnce(0);
                expect(guest.read(stream, bytes, 0, 6, 0)).toBe(2);
                expect([...bytes]).toEqual([0x25, 0x50, 255, 255, 255, 255]);
                const reads = host.read.mock.calls.length;
                expect(guest.read(stream, bytes, 0, 6, size)).toBe(0);
                expect(host.read).toHaveBeenCalledTimes(reads);
                guest.close(stream);
            }),
        ).rejects.toMatchObject({exitCode: 2});
        await expectUnpublished();

        await expect(
            rewrite((guest) => {
                const stream = guest.open('/in/0.pdf', 'r');
                host.read.mockImplementationOnce(() => {
                    throw new Error('injected desktop read error');
                });
                expect(() => guest.read(stream, new Uint8Array(6), 0, 6, 0)).toThrow(expect.objectContaining({errno: QPDF_FS_ERRNO.EIO}));
                guest.close(stream);
            }),
        ).resolves.toMatchObject({exitCode: 0});
        await expectPages(outputPath);
    });

    it('loops over positive host short writes and publishes a complete PDF', async () => {
        const real = await fs;
        host.write.mockImplementation((fd, buffer, offset, length, position) =>
            real.writeSync(fd, buffer, offset, Math.min(length, 17), position),
        );

        await expect(rewrite()).resolves.toMatchObject({exitCode: 0});
        await expectPages(outputPath);
        expect(await readdir(root)).toEqual(['destination.pdf', 'input.pdf']);
    });

    it.each(['zero progress', 'ENOSPC'])('reaches the guest as ENOSPC for %s and leaves the destination intact', async (mode) => {
        const real = await fs;
        const full = Object.assign(new Error('injected full disk'), {code: 'ENOSPC'});
        host.write.mockImplementation(() => {
            if (mode === 'zero progress') {
                return 0;
            }
            throw full;
        });
        await expect(
            rewrite((guest) => {
                const stream = guest.open('/out/0.pdf', 'r+');
                expect(() => guest.write(stream, Uint8Array.of(42), 0, 1, 2 ** 31 + 9)).toThrow(
                    expect.objectContaining({errno: QPDF_FS_ERRNO.ENOSPC}),
                );
                expect(guest.stat('/out/0.pdf').size).toBe(0);
                guest.close(stream);
            }),
        ).rejects.toMatchObject({exitCode: 2});
        await expectUnpublished();

        host.write.mockImplementation(real.writeSync);
        await expect(rewrite()).resolves.toMatchObject({exitCode: 0});
        await expectPages(outputPath);
    });

    it.each(['fsync', 'close'])('discards a stage whose %s fails and accepts the next rewrite', async (operation) => {
        const real = await fs;
        const fault = new Error(`injected output ${operation} failure`);
        let stageFd: number | undefined;
        host.sync.mockImplementationOnce((fd) => {
            stageFd = fd;
            if (operation === 'fsync') {
                throw fault;
            }
            real.fsyncSync(fd);
        });
        host.close.mockImplementation((fd) => {
            real.closeSync(fd);
            // An I/O failure reported by close may occur after the OS released the descriptor.
            if (fd === stageFd && operation === 'close') {
                throw fault;
            }
        });
        await expect(rewrite()).rejects.toBe(fault);
        expect(stageFd).toBeDefined();
        expect(() => real.fstatSync(stageFd!)).toThrow(expect.objectContaining({code: 'EBADF'}));
        await expectUnpublished();

        host.close.mockImplementation(real.closeSync);
        await expect(rewrite()).resolves.toMatchObject({exitCode: 0});
        await expectPages(outputPath);
    });

    it.each(['same path', 'hard link'])('refuses an output alias via %s before replacing bytes', async (aliasKind) => {
        const alias = aliasKind === 'same path' ? inputPath : join(root, 'hardlink.pdf');
        if (aliasKind === 'hard link') {
            await link(inputPath, alias);
        }
        const original = await readFile(inputPath);
        await expect(
            executeDesktopQpdfCommand(wasm.module, factory, {command: 'rewrite', inputPath, outputPath: alias}),
        ).rejects.toMatchObject({
            code: 'invalid-request',
            message: expect.stringContaining('refuses to write output over an input file'),
        });
        expect(await readFile(alias)).toEqual(original);
        expect(await readdir(root)).toEqual(
            aliasKind === 'same path' ? ['destination.pdf', 'input.pdf'] : ['destination.pdf', 'hardlink.pdf', 'input.pdf'],
        );
    });

    it('rewrites a sparse PDF with xref offsets past 2 GiB and refuses a single stream of that size', async () => {
        await writeQpdfRangeFixture(inputPath, 'Sparse page', 223, 'sparse');
        expect((await stat(inputPath)).size).toBeGreaterThan(2 ** 31);
        await expect(rewrite()).resolves.toMatchObject({exitCode: 0});
        const published = await readFile(outputPath);
        expect(published.byteLength).toBeLessThan(4096);
        const document = await PDFDocument.load(published);
        expect(document.getPages().map((page) => page.getWidth())).toEqual([223]);

        await writeQpdfRangeFixture(inputPath, 'Refused page', 227, 'stream');
        expect((await stat(inputPath)).size).toBeGreaterThan(2 ** 31);
        await expect(rewrite()).rejects.toMatchObject({
            code: 'too-large',
            message: expect.stringContaining('error decoding stream data for object 5 0'),
        });
        expect(await readFile(outputPath)).toEqual(published);
        expect(await readdir(root)).toEqual(['destination.pdf', 'input.pdf']);
    });

    it('cancels after the real worker returns a sealed stage and before the client publishes it', async () => {
        const real = await fs;
        host.workerPath = join(root, 'pdf-page-ops-worker.mjs');
        await build({
            entryPoints: ['electron/native-tools/pdfPageOpsWorker.ts'],
            bundle: true,
            platform: 'node',
            format: 'esm',
            outfile: host.workerPath,
            tsconfig: 'tsconfig.base.json',
        });

        const controller = new AbortController();
        const reason = new Error('canceled on the worker receipt');
        const receipts: {reply: unknown; stage: Uint8Array | undefined; destination: string}[] = [];
        host.onWorkerReply.mockImplementationOnce((reply) => {
            const name = real
                .readdirSync(root)
                .find((entry) => !['input.pdf', 'destination.pdf', 'pdf-page-ops-worker.mjs'].includes(entry));
            receipts.push({
                reply,
                stage: name === undefined ? undefined : real.readFileSync(join(root, name)),
                destination: real.readFileSync(outputPath, 'utf8'),
            });
            controller.abort(reason);
        });
        const onTerminationProof = vi.fn<(proof: Promise<boolean>) => void>();
        const command = {command: 'rewrite', inputPath, outputPath} as const;
        try {
            await expect(runDesktopQpdfWasm(command, {wasmPath: wasm.path, signal: controller.signal, onTerminationProof})).rejects.toBe(
                reason,
            );
            expect(receipts).toMatchObject([{reply: {ok: true, data: {exitCode: 0}}, destination: existingDestination}]);
            expect((await PDFDocument.load(receipts[0]!.stage!)).getPageCount()).toBe(2);
            expect(onTerminationProof).toHaveBeenCalledOnce();
            await expect(onTerminationProof.mock.calls[0]![0]).resolves.toBe(true);
            expect(await readFile(outputPath, 'utf8')).toBe(existingDestination);
            expect(await readdir(root)).toEqual(['destination.pdf', 'input.pdf', 'pdf-page-ops-worker.mjs']);

            await expect(runDesktopQpdfWasm(command, {wasmPath: wasm.path})).resolves.toMatchObject({exitCode: 0});
            await expectPages(outputPath);
        } finally {
            host.workerPath = '';
        }
    });
});

describe('Desktop qpdf finalization over an Optimize append extent chain', () => {
    const fs = vi.importActual<typeof import('node:fs')>('node:fs');
    let root: string;
    let basePath: string;
    let controlPath: string;
    let chain: IAppendExtentManifest;
    let factory: TQpdfEmscriptenFactory;
    let qpdf: ReturnType<typeof loadStagedWasmFixture>;

    /** Each PageOps revision draws a fresh random trailer `/ID`; mask its hex digits so equal bytes compare equal. */
    function withoutIds(bytes: Uint8Array) {
        return Buffer.from(bytes)
            .toString('latin1')
            .replace(/\/ID\s*\[\s*<[0-9A-Fa-f]*>\s*<[0-9A-Fa-f]*>\s*\]/gu, (match) => match.replace(/[0-9A-Fa-f](?=[0-9A-Fa-f]*>)/gu, '0'));
    }

    beforeAll(async () => {
        qpdf = loadStagedWasmFixture('public/wasm/evb-qpdf.wasm');
        factory = await loadQpdfModuleFactory(resolvePinnedWasmGlue('public/wasm/evb-qpdf.mjs'));
    });

    beforeEach(async () => {
        const real = await fs;
        host.read.mockReset().mockImplementation(real.readSync);
        host.write.mockReset().mockImplementation(real.writeSync);
        host.sync.mockReset().mockImplementation(real.fsyncSync);
        host.close.mockReset().mockImplementation(real.closeSync);
        root = await mkdtemp(join(tmpdir(), 'evb-qpdf-extents-'));
        basePath = join(root, 'base.pdf');
        controlPath = join(root, 'control.pdf');
        const photo = await PDFDocument.load(await readFile('tests/fixtures/optimize-typeset-photo.pdf'));
        const document = await PDFDocument.create();
        for (const _page of [1, 2]) {
            const [page] = await document.copyPages(photo, [0]);
            document.addPage(page!);
        }
        await writeFile(basePath, await document.save());

        // Two recompress passes: the control writes full copies, the pilot seals one tail per pass.
        const runner = createPdfPageOpsWasmRunner(loadStagedWasmFixture('public/wasm/evb-pdf-page-ops.wasm').module);
        try {
            const pass = (input: string, output: string, page: number, manifest?: IAppendExtentManifest) => {
                const outcome = {sealed: null as IExtentSegment | null};
                executeDesktopPageOpsRequest(
                    runner,
                    {
                        kind: 'recompressImages',
                        inputPath: input,
                        outputPath: output,
                        instructions: {targetDpi: 150, quality: 60, maxByteRatio: 0.9, skipPages: [3 - page]},
                    },
                    manifest === undefined ? {} : {appendExtents: {input: manifest, allowTail: true, simulateCloneMiss: true}},
                    outcome,
                );
                return outcome.sealed;
            };
            pass(basePath, join(root, 'control-1.pdf'), 1);
            pass(join(root, 'control-1.pdf'), controlPath, 2);
            chain = {segments: [{path: basePath, witness: readExtentWitness(basePath)}]};
            for (const page of [1, 2]) {
                chain = {segments: [...chain.segments, pass(basePath, join(root, `pilot-${page}.pdf`), page, chain)!]};
            }
        } finally {
            runner.dispose();
        }
    });

    afterEach(async () => {
        await rm(root, {recursive: true, force: true});
    });

    function finalize(inputPath: string, outputPath: string, linearize: boolean, options: IExecuteDesktopQpdfOptions = {}) {
        return executeDesktopQpdfCommand(
            qpdf.module,
            factory,
            {command: 'optimize-rewrite', inputPath, outputPath, optimize: {compressStreams: true, linearize}},
            {allowedExitCodes: [0, 3], ...options},
        );
    }

    it.each([false, true])('writes the same PDF from the chain as from the full copy (linearize %s)', async (linearize) => {
        expect(chain.segments).toHaveLength(3);
        await finalize(controlPath, join(root, 'out-control.pdf'), linearize);
        await finalize(basePath, join(root, 'out-pilot.pdf'), linearize, {appendExtentInput: chain});
        const pilot = await readFile(join(root, 'out-pilot.pdf'));
        expect(withoutIds(pilot)).toEqual(withoutIds(await readFile(join(root, 'out-control.pdf'))));
        expect((await PDFDocument.load(pilot)).getPageCount()).toBe(2);
        const {stdout} = await finalizeCheck(join(root, 'out-pilot.pdf'), linearize);
        expect(stdout).toContain(linearize ? 'File is linearized' : 'File is not linearized');
    });

    async function finalizeCheck(path: string, linearize: boolean) {
        return executeDesktopQpdfCommand(
            qpdf.module,
            factory,
            {command: 'check', inputPath: path},
            {allowedExitCodes: linearize ? [0] : [0, 3]},
        );
    }

    it('fails on a host read fault inside a tail even when qpdf would exit with warnings', async () => {
        const destination = join(root, 'destination.pdf');
        await writeFile(destination, 'Previously published PDF');
        const baseSize = Number(chain.segments[0]!.witness.size);
        const observed: TQpdfEmscriptenFactory = async (options) => {
            const instance = await factory(options);
            return {
                FS: instance.FS,
                callMain(args) {
                    const guest = instance.FS as IGuestFs;
                    const stream = guest.open('/in/0.pdf', 'r');
                    host.read.mockImplementationOnce(() => {
                        throw new Error('injected tail read error');
                    });
                    expect(() => guest.read(stream, new Uint8Array(6), 0, 6, baseSize + 1)).toThrow(
                        expect.objectContaining({errno: QPDF_FS_ERRNO.EIO}),
                    );
                    guest.close(stream);
                    return instance.callMain(args);
                },
            };
        };
        await expect(
            executeDesktopQpdfCommand(
                qpdf.module,
                observed,
                {
                    command: 'optimize-rewrite',
                    inputPath: basePath,
                    outputPath: destination,
                    optimize: {compressStreams: true, linearize: false},
                },
                {allowedExitCodes: [0, 3], appendExtentInput: chain},
            ),
        ).rejects.toMatchObject({code: 'io', message: expect.stringContaining('host file fault')});
        expect(await readFile(destination, 'utf8')).toBe('Previously published PDF');
    });

    it('creates its stage exclusively and refuses an output that aliases a chain segment', async () => {
        const stage = join(root, 'stage.pdf');
        await writeFile(stage, 'not a qpdf stage');
        await expect(
            finalize(basePath, join(root, 'out.pdf'), false, {appendExtentInput: chain, stagedOutputPath: stage}),
        ).rejects.toMatchObject({code: 'EEXIST'});
        expect(await readFile(stage, 'utf8')).toBe('not a qpdf stage');

        const tail = chain.segments[1]!.path;
        const tailBytes = await readFile(tail);
        await expect(finalize(basePath, tail, false, {appendExtentInput: chain})).rejects.toMatchObject({
            code: 'invalid-request',
            message: expect.stringContaining('refuses to write output over an input file'),
        });
        expect(await readFile(tail)).toEqual(tailBytes);
        await expect(finalize(join(root, 'control-1.pdf'), join(root, 'out.pdf'), false, {appendExtentInput: chain})).rejects.toMatchObject(
            {
                code: 'invalid-request',
            },
        );
    });
});
