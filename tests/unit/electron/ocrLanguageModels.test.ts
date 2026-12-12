import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { join } from 'path';
import { Readable, Writable } from 'node:stream';
import type * as NodeFs from 'fs';
import type * as NodeFsPromises from 'node:fs/promises';
import type * as NodeOs from 'node:os';
import { OCR_LANGUAGE_MODEL_SHA256, OCR_LANGUAGE_MODEL_BYTES } from '@contracts/ocrLanguages';
import type { IOcrModelDownloadProgress } from '@contracts/electronApiOcr';

const tessdataFixtureRoot = join(process.cwd(), 'resources', 'tesseract', 'tessdata');
// A model is a cache: no durability barrier and no working-copy mutation mark.
const MODEL_PROMOTION_OPTIONS = { durable: false, markMutationCommitStarted: false };

const mocks = vi.hoisted(() => ({
    atomicReplace: vi.fn(),
    closeSync: vi.fn(),
    createReadStream: vi.fn(),
    createWriteStream: vi.fn(),
    existsSync: vi.fn(),
    fetch: vi.fn(),
    getOcrRuntimePolicy: vi.fn(),
    mkdir: vi.fn(),
    openSync: vi.fn(),
    readSync: vi.fn(),
    readdir: vi.fn(),
    rename: vi.fn(),
    rm: vi.fn(),
    statSync: vi.fn(),
    writeFile: vi.fn(),
    copyFile: vi.fn(),
    installedPaths: new Set<string>(),
    fileUrl: '/tmp/app.asar/dist/electron/features/ocr/languageModels.js',
    app: {
        isPackaged: true,
        getPath: vi.fn(),
    },
    logger: {
        debug: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    },
}));

vi.mock('electron', () => ({ app: mocks.app }));
vi.mock('os', () => ({ homedir: () => join('/tmp/home') }));
vi.mock('url', () => ({ fileURLToPath: () => mocks.fileUrl }));
vi.mock('fs', async (importOriginal) => {
    const actual = await importOriginal<typeof NodeFs>();
    return {
        ...actual,
        closeSync: (...args: unknown[]) => mocks.closeSync(...args),
        createReadStream: (...args: unknown[]) => mocks.createReadStream(...args),
        createWriteStream: (...args: unknown[]) => mocks.createWriteStream(...args),
        existsSync: (path: string) => mocks.existsSync(path),
        openSync: (...args: unknown[]) => mocks.openSync(...args),
        readSync: (...args: unknown[]) => mocks.readSync(...args),
        statSync: (...args: unknown[]) => mocks.statSync(...args),
    };
});
vi.mock('fs/promises', () => ({
    copyFile: (...args: unknown[]) => mocks.copyFile(...args),
    mkdir: (...args: unknown[]) => mocks.mkdir(...args),
    readdir: (...args: unknown[]) => mocks.readdir(...args),
    rename: (...args: unknown[]) => mocks.rename(...args),
    rm: (...args: unknown[]) => mocks.rm(...args),
    stat: vi.fn(),
    writeFile: (...args: unknown[]) => mocks.writeFile(...args),
}));
vi.mock('@electron/utils/createLogger', () => ({ createLogger: () => mocks.logger }));
// Model promotion goes through `atomicReplace`, whose own tests cover its file
// steps; here it installs the destination, and a plain rename is left for the seed marker.
vi.mock('@electron/utils/atomicReplace', () => ({ atomicReplace: (...args: unknown[]) => mocks.atomicReplace(...args) }));
vi.mock('@electron/features/ocr/main/ocrRuntimePolicy', () => ({ getOcrRuntimePolicy: () => mocks.getOcrRuntimePolicy() }));

describe('ensureRuntimeTessdataSeeded', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
        mocks.installedPaths.clear();
        mocks.fileUrl = join('/tmp/app.asar/dist/electron/features/ocr/languageModels.js');
        mocks.app.isPackaged = true;
        mocks.app.getPath.mockReturnValue(join('/tmp/electron-user-data'));
        mocks.getOcrRuntimePolicy.mockReturnValue({
            globalPageSlots: 3,
            workerPoolSize: 2,
            modelDownloadConcurrency: 3,
        });
        Object.defineProperty(process, 'resourcesPath', {
            configurable: true,
            value: join('/tmp/resources'),
        });
        vi.stubGlobal('fetch', mocks.fetch);
        mocks.existsSync.mockImplementation(
            (path: string) =>
                path === join('/tmp/resources/tesseract/tessdata') ||
                path.startsWith(join('/tmp/resources/tesseract/tessdata/')) ||
                path.includes('.traineddata.seed-') ||
                path.includes('.traineddata.restore-') ||
                path.includes('.traineddata.download-') ||
                mocks.installedPaths.has(path),
        );
        mocks.openSync.mockReturnValue(10);
        mocks.closeSync.mockReturnValue(undefined);
        mocks.statSync.mockReturnValue({
            isFile: () => true,
            size: 4096,
        });
        mocks.readSync.mockImplementation((_fd: number, buffer: Buffer) => {
            buffer.writeUInt32LE(1, 0);
            buffer.writeBigInt64LE(12n, 4);
            return 12;
        });
        mocks.mkdir.mockResolvedValue(undefined);
        mocks.rm.mockResolvedValue(undefined);
        mocks.readdir.mockResolvedValue(['eng.traineddata', 'rus.traineddata', 'notes.txt']);
        mocks.createReadStream.mockImplementation((path: string) =>
            path.includes('eng.traineddata')
                ? Readable.from([readFileSync(join(tessdataFixtureRoot, 'eng.traineddata'))])
                : path.includes('rus.traineddata')
                  ? Readable.from([readFileSync(join(tessdataFixtureRoot, 'rus.traineddata'))])
                  : undefined,
        );
        mocks.createWriteStream.mockImplementation(
            () =>
                new Writable({
                    write(_chunk, _encoding, callback) {
                        callback();
                    },
                }),
        );
        mocks.copyFile.mockResolvedValue(undefined);
        mocks.rename.mockImplementation(async (_source: string, destination: string) => {
            mocks.installedPaths.add(destination);
        });
        mocks.atomicReplace.mockImplementation(async (_source: string, destination: string) => {
            mocks.installedPaths.add(destination);
        });
        mocks.writeFile.mockResolvedValue(undefined);
    });

    afterEach(() => {
        vi.useRealTimers();
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('fails a request whose bundled model stays locked without downloading it, and seeds it once the lock clears', async () => {
        const runtimeDir = join('/tmp/electron-user-data/tessdata');
        const rusModelPath = join(runtimeDir, 'rus.traineddata');
        let rusLocked = true;
        // A Windows reader holding the old file refuses its replacement on every try.
        mocks.atomicReplace.mockImplementation(async (_source: string, destination: string) => {
            if (destination === rusModelPath && rusLocked) {
                throw Object.assign(new Error(`EPERM: operation not permitted, rename -> '${destination}'`), { code: 'EPERM' });
            }
            mocks.installedPaths.add(destination);
        });
        mocks.fetch.mockRejectedValue(new Error('the network must not be used'));

        const { ensureTessdataLanguages } = await import('@electron/features/ocr/languageModels');
        await ensureTessdataLanguages(['eng']);

        // A download would wait out the retry backoff; drive any timer it sets.
        vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
        const locked = expect(ensureTessdataLanguages(['rus'])).rejects.toMatchObject({ code: 'EPERM' });
        await vi.runAllTimersAsync();
        await locked;
        vi.useRealTimers();
        expect(mocks.atomicReplace).toHaveBeenCalledWith(
            expect.stringContaining('rus.traineddata.restore-'),
            rusModelPath,
            MODEL_PROMOTION_OPTIONS,
        );
        expect(mocks.rename).not.toHaveBeenCalledWith(expect.stringContaining('.traineddata.'), expect.anything());
        expect(mocks.fetch).not.toHaveBeenCalled();
        expect(mocks.installedPaths.has(rusModelPath)).toBe(false);

        // Another language is unaffected while the lock holds.
        await ensureTessdataLanguages(['eng']);

        rusLocked = false;
        await ensureTessdataLanguages(['rus']);
        expect(mocks.installedPaths.has(rusModelPath)).toBe(true);
        expect(mocks.fetch).not.toHaveBeenCalled();
    });

    it('validates traineddata headers with a deterministic readability check', async () => {
        mocks.existsSync.mockImplementation((path: string) => path.endsWith('.traineddata'));
        const { validateTraineddataFile } = await import('@electron/features/ocr/languageModels');

        expect(validateTraineddataFile(join('/tmp/eng.traineddata'))).toEqual({ valid: true });

        mocks.readSync.mockImplementationOnce((_fd: number, buffer: Buffer) => {
            buffer.writeUInt32LE(1, 0);
            buffer.writeBigInt64LE(99_999n, 4);
            return 12;
        });

        expect(validateTraineddataFile(join('/tmp/bad.traineddata'))).toMatchObject({
            valid: false,
            error: expect.stringContaining('out-of-range component offset'),
        });
    });

    it('invalidates a cached verification after a same-size in-place mutation', async () => {
        mocks.fileUrl = join('/repo/electron/features/ocr/languageModels.ts');
        mocks.app.isPackaged = false;
        vi.spyOn(process, 'cwd').mockReturnValue(join('/repo'));
        const modelPath = join('/repo/resources/tesseract/tessdata/eng.traineddata');
        const originalBytes = readFileSync(join(tessdataFixtureRoot, 'eng.traineddata'));
        let modelBytes = Buffer.from(originalBytes);
        let mtimeMs = 1;
        mocks.existsSync.mockImplementation((path: string) => path === join('/repo/resources/tesseract') || path === modelPath);
        mocks.statSync.mockImplementation(() => ({
            isFile: () => true,
            size: modelBytes.length,
            mtimeMs,
            ctimeMs: mtimeMs,
            dev: 1,
            ino: 1,
        }));
        mocks.createReadStream.mockImplementation(() => Readable.from([modelBytes]));
        const { getOcrLanguageModelStates } = await import('@electron/features/ocr/languageModels');

        expect((await getOcrLanguageModelStates()).find((language) => language.code === 'eng')?.state).toBe('installed');
        modelBytes = Buffer.from(originalBytes);
        modelBytes[modelBytes.length - 1]! ^= 1;
        mtimeMs = 2;

        expect((await getOcrLanguageModelStates()).find((language) => language.code === 'eng')?.state).toBe('missing');
        expect(mocks.createReadStream).toHaveBeenCalledTimes(2);
    });
});

// The download contract is the verified file a consumer can use, including
// when another consumer stops waiting. Keep the filesystem and model real.
describe('verified model download publication', () => {
    let runtimeRoot: string;
    let files: typeof NodeFsPromises;
    let modelBytes: Buffer;
    let resourcesPathDescriptor: PropertyDescriptor | undefined;

    const engModelBytes = readFileSync(join(tessdataFixtureRoot, 'eng.traineddata'));

    beforeEach(async () => {
        vi.resetModules();
        vi.doUnmock('fs');
        vi.doUnmock('fs/promises');
        vi.doUnmock('@electron/utils/atomicReplace');
        files = await vi.importActual<typeof NodeFsPromises>('node:fs/promises');
        const { tmpdir } = await vi.importActual<typeof NodeOs>('node:os');
        runtimeRoot = await files.mkdtemp(join(tmpdir(), 'ocr-model-publication-'));
        modelBytes = engModelBytes;
        mocks.app.isPackaged = true;
        mocks.app.getPath.mockReturnValue(runtimeRoot);
        mocks.getOcrRuntimePolicy.mockReturnValue({ modelDownloadConcurrency: 3 });
        resourcesPathDescriptor = Object.getOwnPropertyDescriptor(process, 'resourcesPath');
        Object.defineProperty(process, 'resourcesPath', {
            configurable: true,
            value: join(runtimeRoot, 'empty-bundle'),
        });
    });

    afterEach(async () => {
        vi.unstubAllGlobals();
        if (resourcesPathDescriptor) {
            Object.defineProperty(process, 'resourcesPath', resourcesPathDescriptor);
        } else {
            Reflect.deleteProperty(process, 'resourcesPath');
        }
        await files.rm(runtimeRoot, {
            recursive: true,
            force: true,
        });
    });

    async function expectVerifiedModel(code: keyof typeof OCR_LANGUAGE_MODEL_SHA256 = 'eng') {
        const installed = await files.readFile(join(runtimeRoot, 'tessdata', `${code}.traineddata`));
        expect(createHash('sha256').update(installed).digest('hex')).toBe(OCR_LANGUAGE_MODEL_SHA256[code]);
        expect(await files.readdir(join(runtimeRoot, 'tessdata'))).toEqual([`${code}.traineddata`]);
    }

    it.each([
        {
            code: 'eng',
            source: 'eng',
        },
    ] as const)('publishes pinned $code from $source, then uses it offline', async ({ code, source }) => {
        let transientFailurePending = code === 'eng';
        vi.stubGlobal('fetch', async (url: string, init: RequestInit) => {
            if (
                url !==
                `https://raw.githubusercontent.com/evb0110/evb-ocr-models/2fa989c591b7ea28b54d956878ab3a995a319912/${source}.traineddata`
            ) {
                return new Response(null, { status: 404 });
            }
            if (init.method === 'HEAD') {
                return new Response(null, { status: 200 });
            }
            if (transientFailurePending) {
                transientFailurePending = false;
                return new Response(null, { status: 503 });
            }
            return new Response(
                new ReadableStream<Uint8Array>({
                    start(controller) {
                        controller.enqueue(modelBytes);
                        controller.close();
                    },
                }),
            );
        });
        const { ensureTessdataLanguages } = await import('@electron/features/ocr/languageModels');

        const progress: IOcrModelDownloadProgress[] = [];
        await ensureTessdataLanguages([code], { onProgress: (update) => progress.push(update) });
        expect(OCR_LANGUAGE_MODEL_BYTES[code]).toBe(modelBytes.length);
        expect(progress[0]).toMatchObject({
            languageCode: code,
            receivedBytes: 0,
            totalBytes: modelBytes.length,
            attempt: 1,
        });
        expect(progress.at(-1)).toMatchObject({
            receivedBytes: modelBytes.length,
            totalBytes: modelBytes.length,
            retrying: false,
        });
        expect(progress.some((update) => update.retrying)).toBe(code === 'eng');
        vi.stubGlobal('fetch', () => {
            throw new Error('offline');
        });
        await ensureTessdataLanguages([code]);
        await expectVerifiedModel(code);
    });

    it('keeps a shared download usable when one consumer cancels', async () => {
        const started = Promise.withResolvers<undefined>();
        let deliverBody = () => {};
        vi.stubGlobal('fetch', async (_url: string, init: RequestInit) => {
            if (init.method === 'HEAD') {
                return new Response(null, { status: 200 });
            }
            return new Response(
                new ReadableStream<Uint8Array>({
                    start(controller) {
                        deliverBody = () => {
                            controller.enqueue(modelBytes);
                            controller.close();
                        };
                        started.resolve(undefined);
                    },
                }),
            );
        });
        const { ensureTessdataLanguages, getOcrLanguageModelStates } = await import('@electron/features/ocr/languageModels');
        const canceled = new AbortController();
        const firstProgress: IOcrModelDownloadProgress[] = [];
        const secondProgress: IOcrModelDownloadProgress[] = [];
        const first = ensureTessdataLanguages(['eng'], {
            signal: canceled.signal,
            onProgress: (update) => firstProgress.push(update),
        });
        const firstOutcome = first.catch((error) => error as Error);
        await started.promise;
        const second = ensureTessdataLanguages(['eng'], { onProgress: (update) => secondProgress.push(update) });
        expect((await getOcrLanguageModelStates()).find((language) => language.code === 'eng')?.state).toBe('downloading');
        canceled.abort();
        expect(await firstOutcome).toMatchObject({ name: 'AbortError' });
        const progressAtCancel = [...firstProgress];
        deliverBody();

        await second;
        await expectVerifiedModel();
        expect(firstProgress).toEqual(progressAtCancel);
        expect(secondProgress[0]).toEqual(firstProgress.at(-1));
        expect(secondProgress.at(-1)?.receivedBytes).toBe(modelBytes.length);
    });

    it('leaves no usable model or staging file after a checksum mismatch', async () => {
        const changedBytes = Buffer.from(modelBytes);
        changedBytes[changedBytes.length - 1]! ^= 1;
        vi.stubGlobal('fetch', async (_url: string, init: RequestInit) =>
            init.method === 'HEAD' ? new Response(null, { status: 200 }) : new Response(new Uint8Array(changedBytes)),
        );
        const { ensureTessdataLanguages } = await import('@electron/features/ocr/languageModels');

        await expect(ensureTessdataLanguages(['eng'])).rejects.toMatchObject({ code: 'CHECKSUM_MISMATCH' });
        expect(await files.readdir(join(runtimeRoot, 'tessdata'))).toEqual([]);
    });
});
