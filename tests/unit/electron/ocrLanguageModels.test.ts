import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {join} from 'path';
import {escapeRegExp} from 'es-toolkit/string';
import {Readable, Writable} from 'node:stream';
import type * as NodeFs from 'fs';
import type * as NodeFsPromises from 'node:fs/promises';
import type * as NodeOs from 'node:os';
import {OCR_LANGUAGE_MODEL_SHA256, OCR_LANGUAGE_MODEL_BYTES} from '@contracts/ocrLanguages';
import type {IOcrModelDownloadProgress} from '@contracts/electronApiOcr';

const tessdataFixtureRoot = join(process.cwd(), 'resources', 'tesseract', 'tessdata');
// A model is a cache: no durability barrier and no working-copy mutation mark.
const MODEL_PROMOTION_OPTIONS = {durable: false, markMutationCommitStarted: false};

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

vi.mock('electron', () => ({app: mocks.app}));
vi.mock('os', () => ({homedir: () => join('/tmp/home')}));
vi.mock('url', () => ({fileURLToPath: () => mocks.fileUrl}));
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
vi.mock('@electron/utils/createLogger', () => ({createLogger: () => mocks.logger}));
// Model promotion goes through `atomicReplace`, whose own tests cover its file
// steps; here it installs the destination, and a plain rename is left for the seed marker.
vi.mock('@electron/utils/atomicReplace', () => ({atomicReplace: (...args: unknown[]) => mocks.atomicReplace(...args)}));
vi.mock('@electron/features/ocr/main/ocrRuntimePolicy', () => ({getOcrRuntimePolicy: () => mocks.getOcrRuntimePolicy()}));

// A response body that sends one chunk per interval and, after `stallAfter`
// chunks, stops sending without ending.
function pacedBody(
    bytes: Buffer,
    {
        chunks,
        intervalMs,
        stallAfter = chunks,
    }: {
        chunks: number;
        intervalMs: number;
        stallAfter?: number;
    },
) {
    const chunkSize = Math.ceil(bytes.length / chunks);
    let sent = 0;
    return new ReadableStream<Uint8Array>({
        pull: (controller) =>
            new Promise<void>((delivered) => {
                if (sent === stallAfter) {
                    return;
                }
                setTimeout(() => {
                    controller.enqueue(bytes.subarray(sent * chunkSize, (sent + 1) * chunkSize));
                    sent++;
                    if (sent === chunks) {
                        controller.close();
                    }
                    delivered();
                }, intervalMs);
            }),
    });
}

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

    it('shares one async seed of the bundled models', async () => {
        const {ensureRuntimeTessdataSeeded, getRuntimeTessdataDir} = await import('@electron/features/ocr/languageModels');
        const runtimeDir = getRuntimeTessdataDir();

        await Promise.all([ensureRuntimeTessdataSeeded(), ensureRuntimeTessdataSeeded()]);
        await ensureRuntimeTessdataSeeded();

        expect(mocks.readdir).toHaveBeenCalledTimes(1);
        expect(mocks.mkdir).toHaveBeenCalledTimes(1);
        expect(mocks.copyFile).toHaveBeenCalledTimes(2);
        expect(mocks.copyFile.mock.calls.map((call) => call[0])).toEqual([
            join('/tmp/resources/tesseract/tessdata/eng.traineddata'),
            join('/tmp/resources/tesseract/tessdata/rus.traineddata'),
        ]);
        expect(
            mocks.copyFile.mock.calls.every(
                (call) => typeof call[1] === 'string' && call[1].startsWith(join(runtimeDir, '')) && call[1].includes('.seed-'),
            ),
        ).toBe(true);
        expect(mocks.writeFile).toHaveBeenCalledWith(
            expect.stringMatching(/\.evb-seeded-e12c65a915945e4c28e237a9b52bc4a8f39a0cec-[a-f0-9]+\..+[.]tmp$/u),
            expect.stringContaining('"bundledFiles":["eng.traineddata","rus.traineddata"]'),
            {
                encoding: 'utf8',
                mode: 0o600,
            },
        );
        expect(mocks.atomicReplace.mock.calls).toEqual([
            [expect.stringContaining('eng.traineddata.seed-'), join(runtimeDir, 'eng.traineddata'), MODEL_PROMOTION_OPTIONS],
            [expect.stringContaining('rus.traineddata.seed-'), join(runtimeDir, 'rus.traineddata'), MODEL_PROMOTION_OPTIONS],
        ]);
        // Only the seed marker is renamed into place.
        expect(mocks.rename).toHaveBeenCalledOnce();
        expect(mocks.rename).toHaveBeenCalledWith(
            expect.stringMatching(/[.]tmp$/u),
            expect.stringContaining('.evb-seeded-e12c65a915945e4c28e237a9b52bc4a8f39a0cec'),
        );
    });

    it('skips reseeding when the packaged resource version is current', async () => {
        mocks.existsSync.mockImplementation(
            (path: string) =>
                path === join('/tmp/resources/tesseract/tessdata') || path.includes('.evb-seeded-e12c65a915945e4c28e237a9b52bc4a8f39a0cec'),
        );
        const {ensureRuntimeTessdataSeeded} = await import('@electron/features/ocr/languageModels');

        await ensureRuntimeTessdataSeeded();

        expect(mocks.readdir).toHaveBeenCalledOnce();
        expect(mocks.copyFile).not.toHaveBeenCalled();
    });

    it('restores a missing packaged model after a current seed marker without downloading', async () => {
        const runtimeModelPath = join('/tmp/electron-user-data/tessdata/eng.traineddata');
        const stagingModelPath = new RegExp(`${escapeRegExp(runtimeModelPath)}\\.(?:seed|restore)-`, 'u');
        let installed = false;
        mocks.existsSync.mockImplementation(
            (path: string) =>
                path === join('/tmp/resources/tesseract/tessdata') ||
                path === join('/tmp/resources/tesseract/tessdata/eng.traineddata') ||
                path.includes('.evb-seeded-e12c65a915945e4c28e237a9b52bc4a8f39a0cec') ||
                stagingModelPath.test(path) ||
                (path === runtimeModelPath && installed),
        );
        mocks.atomicReplace.mockImplementation(async (_source: string, destination: string) => {
            if (destination === runtimeModelPath) {
                installed = true;
            }
        });

        const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');
        await ensureTessdataLanguages(['eng']);

        expect(mocks.fetch).not.toHaveBeenCalled();
        expect(mocks.copyFile).toHaveBeenCalledWith(
            join('/tmp/resources/tesseract/tessdata/eng.traineddata'),
            expect.stringMatching(stagingModelPath),
        );
        expect(mocks.atomicReplace).toHaveBeenCalledWith(
            expect.stringMatching(stagingModelPath),
            runtimeModelPath,
            MODEL_PROMOTION_OPTIONS,
        );
        expect(mocks.rename).not.toHaveBeenCalledWith(expect.stringMatching(stagingModelPath), expect.anything());
    });

    it('falls through to the validated download when the packaged model is unavailable', async () => {
        mocks.existsSync.mockImplementation(
            (path: string) =>
                path === join('/tmp/resources/tesseract/tessdata') || path.includes('.evb-seeded-e12c65a915945e4c28e237a9b52bc4a8f39a0cec'),
        );
        mocks.fetch.mockRejectedValue(Object.assign(new Error('getaddrinfo EAI_AGAIN raw.githubusercontent.com'), {code: 'EAI_AGAIN'}));

        const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');
        // The failed attempts wait out the product's retry backoff; drive it with fake timers.
        vi.useFakeTimers({toFake: ['setTimeout', 'clearTimeout']});
        const outcome = expect(ensureTessdataLanguages(['eng'])).rejects.toMatchObject({code: 'NETWORK_UNREACHABLE'});
        await vi.runAllTimersAsync();
        await outcome;
        expect(mocks.fetch).toHaveBeenCalled();
        expect(mocks.atomicReplace).not.toHaveBeenCalled();
    });

    it.each([
        {
            failure: 'copy',
            arrange: () => mocks.copyFile.mockRejectedValue(Object.assign(new Error('ENOSPC: no space left on device'), {code: 'ENOSPC'})),
        },
        {
            failure: 'verification',
            arrange: () =>
                mocks.createReadStream.mockImplementation((path: string) =>
                    Readable.from([
                        path.includes('.traineddata.restore-')
                            ? Buffer.from('truncated copy')
                            : readFileSync(join(tessdataFixtureRoot, 'eng.traineddata')),
                    ]),
                ),
        },
    ])('falls through to the download when restoring the packaged model fails its $failure', async ({arrange}) => {
        mocks.existsSync.mockImplementation(
            (path: string) =>
                path === join('/tmp/resources/tesseract/tessdata') ||
                path === join('/tmp/resources/tesseract/tessdata/eng.traineddata') ||
                path.includes('.evb-seeded-e12c65a915945e4c28e237a9b52bc4a8f39a0cec') ||
                path.includes('.traineddata.restore-'),
        );
        arrange();
        mocks.fetch.mockRejectedValue(Object.assign(new Error('getaddrinfo EAI_AGAIN raw.githubusercontent.com'), {code: 'EAI_AGAIN'}));

        const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');
        vi.useFakeTimers({toFake: ['setTimeout', 'clearTimeout']});
        const outcome = expect(ensureTessdataLanguages(['eng'])).rejects.toMatchObject({code: 'NETWORK_UNREACHABLE'});
        await vi.runAllTimersAsync();
        await outcome;
        expect(mocks.copyFile).toHaveBeenCalledWith(
            join('/tmp/resources/tesseract/tessdata/eng.traineddata'),
            expect.stringContaining('eng.traineddata.restore-'),
        );
        expect(mocks.atomicReplace).not.toHaveBeenCalled();
        expect(mocks.fetch).toHaveBeenCalled();
    });

    it('reclaims a failed seed staging file and restores the packaged copy for the same request', async () => {
        const runtimeModelPath = join('/tmp/electron-user-data/tessdata/eng.traineddata');
        const stagingModelPath = new RegExp(`${escapeRegExp(runtimeModelPath)}\\.(?:seed|restore)-`, 'u');
        let installed = false;
        mocks.existsSync.mockImplementation(
            (path: string) =>
                path === join('/tmp/resources/tesseract/tessdata') ||
                path === join('/tmp/resources/tesseract/tessdata/eng.traineddata') ||
                path.includes('.evb-seeded-e12c65a915945e4c28e237a9b52bc4a8f39a0cec') ||
                stagingModelPath.test(path) ||
                (path === runtimeModelPath && installed),
        );
        mocks.copyFile.mockRejectedValueOnce(new Error('copy failed'));
        mocks.atomicReplace.mockImplementation(async (_source: string, destination: string) => {
            if (destination === runtimeModelPath) {
                installed = true;
            }
        });

        const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');
        await ensureTessdataLanguages(['eng']);

        expect(mocks.rm).toHaveBeenCalledWith(expect.stringMatching(/eng\.traineddata\.seed-/u), {force: true});
        expect(mocks.fetch).not.toHaveBeenCalled();
        expect(mocks.atomicReplace).toHaveBeenCalledWith(
            expect.stringMatching(/eng\.traineddata\.restore-/u),
            runtimeModelPath,
            MODEL_PROMOTION_OPTIONS,
        );
        expect(mocks.rename).not.toHaveBeenCalledWith(expect.stringMatching(/eng\.traineddata\.restore-/u), expect.anything());
    });

    it('seeds the other bundled models past a locked one and seeds that one on a later request without network', async () => {
        const runtimeDir = join('/tmp/electron-user-data/tessdata');
        const rusModelPath = join(runtimeDir, 'rus.traineddata');
        let rusLocked = true;
        // A Windows reader holding the old file refuses its replacement.
        mocks.atomicReplace.mockImplementation(async (_source: string, destination: string) => {
            if (destination === rusModelPath && rusLocked) {
                throw Object.assign(new Error(`EPERM: operation not permitted, rename -> '${destination}'`), {code: 'EPERM'});
            }
            mocks.installedPaths.add(destination);
        });
        mocks.fetch.mockRejectedValue(new Error('the network must not be used'));

        const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');
        await ensureTessdataLanguages(['eng']);

        expect(mocks.installedPaths.has(join(runtimeDir, 'eng.traineddata'))).toBe(true);
        expect(mocks.installedPaths.has(rusModelPath)).toBe(false);
        expect(mocks.writeFile).not.toHaveBeenCalledWith(expect.stringContaining('.evb-seeded-'), expect.anything(), expect.anything());

        rusLocked = false;
        await ensureTessdataLanguages(['rus']);

        expect(mocks.readdir).toHaveBeenCalledTimes(2);
        expect(mocks.copyFile.mock.calls.filter((call) => String(call[1]).includes('eng.traineddata'))).toHaveLength(1);
        expect(mocks.installedPaths.has(rusModelPath)).toBe(true);
        expect(mocks.fetch).not.toHaveBeenCalled();
    });

    it('fails a request whose bundled model stays locked without downloading it, and seeds it once the lock clears', async () => {
        const runtimeDir = join('/tmp/electron-user-data/tessdata');
        const rusModelPath = join(runtimeDir, 'rus.traineddata');
        let rusLocked = true;
        // A Windows reader holding the old file refuses its replacement on every try.
        mocks.atomicReplace.mockImplementation(async (_source: string, destination: string) => {
            if (destination === rusModelPath && rusLocked) {
                throw Object.assign(new Error(`EPERM: operation not permitted, rename -> '${destination}'`), {code: 'EPERM'});
            }
            mocks.installedPaths.add(destination);
        });
        mocks.fetch.mockRejectedValue(new Error('the network must not be used'));

        const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');
        await ensureTessdataLanguages(['eng']);

        // A download would wait out the retry backoff; drive any timer it sets.
        vi.useFakeTimers({toFake: ['setTimeout', 'clearTimeout']});
        const locked = expect(ensureTessdataLanguages(['rus'])).rejects.toMatchObject({code: 'EPERM'});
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

    it('uses Electron userData as the packaged runtime tessdata base', async () => {
        mocks.app.getPath.mockReturnValue(join('/tmp/profile/user-data'));
        const {getRuntimeTessdataDir} = await import('@electron/features/ocr/languageModels');

        expect(getRuntimeTessdataDir()).toBe(join('/tmp/profile/user-data/tessdata'));
        expect(mocks.app.getPath).toHaveBeenCalledWith('userData');
    });

    it('resolves bundled tessdata from the repository resources directory in development', async () => {
        mocks.fileUrl = join('/repo/electron/features/ocr/languageModels.ts');
        mocks.app.isPackaged = false;
        vi.spyOn(process, 'cwd').mockReturnValue(join('/repo'));
        mocks.existsSync.mockImplementation((path: string) => path === join('/repo/resources/tesseract'));
        const {getRuntimeTessdataDir} = await import('@electron/features/ocr/languageModels');

        expect(getRuntimeTessdataDir()).toBe(join('/repo/resources/tesseract/tessdata'));
    });

    it('uses a pinned tessdata_best source ref', async () => {
        const {TESSDATA_BEST_REF} = await import('@electron/features/ocr/languageModels');

        expect(TESSDATA_BEST_REF).toMatch(/^[a-f0-9]{40}$/u);
        expect(TESSDATA_BEST_REF).toBe('e12c65a915945e4c28e237a9b52bc4a8f39a0cec');
    });

    it('validates traineddata headers with a deterministic readability check', async () => {
        mocks.existsSync.mockImplementation((path: string) => path.endsWith('.traineddata'));
        const {validateTraineddataFile} = await import('@electron/features/ocr/languageModels');

        expect(validateTraineddataFile(join('/tmp/eng.traineddata'))).toEqual({valid: true});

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

    it('hashes a model incrementally across multiple chunks', async () => {
        const chunks = [Buffer.from('first model chunk'), Buffer.from('second model chunk'), Buffer.from('third model chunk')];
        mocks.createReadStream.mockReturnValue(Readable.from(chunks));
        const {hashFileSha256} = await import('@electron/utils/hashFileSha256');

        await expect(hashFileSha256(join('/tmp/eng.traineddata'))).resolves.toBe(
            createHash('sha256').update(Buffer.concat(chunks)).digest('hex'),
        );
        expect(mocks.createReadStream).toHaveBeenCalledWith(join('/tmp/eng.traineddata'));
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
        const {getOcrLanguageModelStates} = await import('@electron/features/ocr/languageModels');

        expect((await getOcrLanguageModelStates()).find((language) => language.code === 'eng')?.state).toBe('installed');
        modelBytes = Buffer.from(originalBytes);
        modelBytes[modelBytes.length - 1]! ^= 1;
        mtimeMs = 2;

        expect((await getOcrLanguageModelStates()).find((language) => language.code === 'eng')?.state).toBe('missing');
        expect(mocks.createReadStream).toHaveBeenCalledTimes(2);
    });

    it('rejects a downloaded model whose streamed checksum does not match', async () => {
        mocks.fileUrl = join('/repo/electron/features/ocr/languageModels.ts');
        mocks.app.isPackaged = false;
        vi.spyOn(process, 'cwd').mockReturnValue(join('/repo'));
        mocks.existsSync.mockImplementation(
            (path: string) => path === join('/repo/resources/tesseract') || path.includes('.traineddata.download-'),
        );
        mocks.fetch.mockImplementation(async () => new Response('downloaded model bytes'));
        mocks.createReadStream.mockReturnValue(Readable.from([Buffer.from('downloaded '), Buffer.from('model bytes')]));
        const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');

        await expect(ensureTessdataLanguages(['eng'])).rejects.toMatchObject({
            code: 'CHECKSUM_MISMATCH',
            retryable: false,
        });
        expect(mocks.atomicReplace).not.toHaveBeenCalled();
    });

    it('destroys the model stream when checksum verification is aborted mid-stream', async () => {
        let resolveSecondRead: (() => void) | undefined;
        const secondReadStarted = new Promise<void>((resolve) => {
            resolveSecondRead = resolve;
        });
        let readCount = 0;
        const stream = new Readable({
            read() {
                if (readCount++ === 0) {
                    this.push(Buffer.from('first model chunk'));
                    return;
                }
                resolveSecondRead?.();
            },
        });
        const destroy = vi.spyOn(stream, 'destroy');
        mocks.createReadStream.mockReturnValue(stream);
        const controller = new AbortController();
        const {hashFileSha256} = await import('@electron/utils/hashFileSha256');
        const checksumPromise = hashFileSha256(join('/tmp/eng.traineddata'), controller.signal);

        await secondReadStarted;
        controller.abort();

        await expect(checksumPromise).rejects.toMatchObject({name: 'AbortError'});
        expect(destroy).toHaveBeenCalledWith(expect.objectContaining({name: 'AbortError'}));
    });

    it('does not publish a downloaded model after checksum verification is aborted', async () => {
        mocks.fileUrl = join('/repo/electron/features/ocr/languageModels.ts');
        mocks.app.isPackaged = false;
        vi.spyOn(process, 'cwd').mockReturnValue(join('/repo'));
        mocks.existsSync.mockImplementation(
            (path: string) => path === join('/repo/resources/tesseract') || path.includes('.traineddata.download-'),
        );
        mocks.fetch.mockImplementation(async () => new Response('downloaded model bytes'));
        let resolveSecondRead: (() => void) | undefined;
        const secondReadStarted = new Promise<void>((resolve) => {
            resolveSecondRead = resolve;
        });
        let readCount = 0;
        mocks.createReadStream.mockReturnValue(
            new Readable({
                read() {
                    if (readCount++ === 0) {
                        this.push(Buffer.from('first model chunk'));
                        return;
                    }
                    resolveSecondRead?.();
                },
            }),
        );
        const controller = new AbortController();
        const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');
        const downloadPromise = ensureTessdataLanguages(['eng'], {signal: controller.signal});

        await secondReadStarted;
        controller.abort();

        await expect(downloadPromise).rejects.toMatchObject({name: 'AbortError'});
        await vi.waitFor(() => {
            expect(mocks.rm).toHaveBeenCalledWith(expect.stringContaining('.traineddata.download-'), {force: true});
        });
        expect(mocks.atomicReplace).not.toHaveBeenCalled();
    });

    it('uses the OCR runtime policy to cap downloads across concurrent callers', async () => {
        mocks.fileUrl = join('/repo/electron/features/ocr/languageModels.ts');
        mocks.app.isPackaged = false;
        vi.spyOn(process, 'cwd').mockReturnValue(join('/repo'));
        mocks.existsSync.mockImplementation((path: string) => path === join('/repo/resources/tesseract'));
        mocks.getOcrRuntimePolicy.mockReturnValue({
            globalPageSlots: 1,
            workerPoolSize: 1,
            modelDownloadConcurrency: 1,
        });
        let resolveGetStarted: (() => void) | undefined;
        const getStarted = new Promise<void>((resolve) => {
            resolveGetStarted = resolve;
        });
        mocks.fetch.mockImplementation(async (_url: string, init?: RequestInit) => {
            if (init?.method === 'HEAD') {
                return {
                    ok: true,
                    status: 200,
                };
            }

            resolveGetStarted?.();
            return new Promise((_resolve, reject) => {
                const signal = init?.signal;
                signal?.addEventListener('abort', () => reject(signal.reason), {once: true});
            });
        });
        const firstController = new AbortController();
        const secondController = new AbortController();
        const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');
        const firstDownload = ensureTessdataLanguages(['eng'], {signal: firstController.signal});
        const secondDownload = ensureTessdataLanguages(['deu'], {signal: secondController.signal});

        await getStarted;
        await new Promise((resolve) => setImmediate(resolve));

        expect(mocks.fetch).toHaveBeenCalledTimes(2);
        firstController.abort();
        secondController.abort();
        await expect(firstDownload).rejects.toMatchObject({name: 'AbortError'});
        await expect(secondDownload).rejects.toMatchObject({name: 'AbortError'});
        expect(mocks.getOcrRuntimePolicy).toHaveBeenCalled();
    });

    it('treats offline model downloads as retryable after precheck', async () => {
        mocks.fileUrl = join('/repo/electron/features/ocr/languageModels.ts');
        mocks.app.isPackaged = false;
        vi.spyOn(process, 'cwd').mockReturnValue(join('/repo'));
        mocks.existsSync.mockImplementation((path: string) => path === join('/repo/resources/tesseract'));
        const offlineError = Object.assign(new Error('getaddrinfo EAI_AGAIN raw.githubusercontent.com'), {code: 'EAI_AGAIN'});
        mocks.fetch.mockRejectedValue(offlineError);

        const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');

        // Each retry waits out the product's backoff; drive it with fake timers.
        vi.useFakeTimers({toFake: ['setTimeout', 'clearTimeout']});
        const outcome = expect(ensureTessdataLanguages(['eng'])).rejects.toMatchObject({
            retryable: true,
            code: 'NETWORK_UNREACHABLE',
        });
        await vi.runAllTimersAsync();
        await outcome;
        expect(mocks.fetch).toHaveBeenCalledTimes(4);
        expect(String(mocks.fetch.mock.calls[0]?.[0])).toContain(
            'raw.githubusercontent.com/tesseract-ocr/tessdata_best/e12c65a915945e4c28e237a9b52bc4a8f39a0cec/eng.traineddata',
        );
    });

    describe('on a slow connection', () => {
        const modelPath = join('/repo/resources/tesseract/tessdata/eng.traineddata');
        const modelBytes = readFileSync(join(tessdataFixtureRoot, 'eng.traineddata'));
        let written: Buffer[];
        let getTimes: number[];

        beforeEach(() => {
            vi.useFakeTimers({toFake: ['setTimeout', 'clearTimeout', 'Date']});
            mocks.fileUrl = join('/repo/electron/features/ocr/languageModels.ts');
            mocks.app.isPackaged = false;
            vi.spyOn(process, 'cwd').mockReturnValue(join('/repo'));
            mocks.existsSync.mockImplementation(
                (path: string) =>
                    path === join('/repo/resources/tesseract') || path.includes('.traineddata.download-') || mocks.installedPaths.has(path),
            );
            written = [];
            mocks.createWriteStream.mockImplementation(
                () =>
                    new Writable({
                        write(chunk: Buffer, _encoding, callback) {
                            written.push(chunk);
                            callback();
                        },
                    }),
            );
            mocks.createReadStream.mockImplementation(() => Readable.from([Buffer.concat(written)]));
            getTimes = [];
        });

        function serveModel(body: () => ReadableStream<Uint8Array>) {
            mocks.fetch.mockImplementation(async (_url: string, init?: RequestInit) => {
                if (init?.method === 'HEAD') {
                    return new Response(null, {status: 200});
                }
                getTimes.push(Date.now());
                written = [];
                return new Response(body());
            });
        }

        it('publishes a model that arrives steadily for ten minutes', async () => {
            serveModel(() =>
                pacedBody(modelBytes, {
                    chunks: 10,
                    intervalMs: 60_000,
                }),
            );
            const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');
            const startedAt = Date.now();
            const download = ensureTessdataLanguages(['eng']);

            await vi.runAllTimersAsync();
            await download;

            expect(Date.now() - startedAt).toBe(600_000);
            expect(getTimes).toHaveLength(1);
            expect(Buffer.concat(written).equals(modelBytes)).toBe(true);
            expect(mocks.atomicReplace).toHaveBeenCalledWith(
                expect.stringContaining('.traineddata.download-'),
                modelPath,
                MODEL_PROMOTION_OPTIONS,
            );
        });

        it('retries an attempt 90 seconds after its body stops arriving', async () => {
            serveModel(() =>
                pacedBody(modelBytes, {
                    chunks: 10,
                    intervalMs: 60_000,
                    stallAfter: 3,
                }),
            );
            const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');
            const startedAt = Date.now();
            const outcome = ensureTessdataLanguages(['eng']).catch((error: unknown) => error);

            await vi.advanceTimersByTimeAsync(180_000 + 89_999);
            expect(getTimes).toHaveLength(1);
            await vi.runAllTimersAsync();

            expect(await outcome).toMatchObject({
                code: 'DOWNLOAD_TIMEOUT',
                retryable: true,
            });
            // Each attempt receives its last chunk at 180 s and stalls 90 s
            // later; retries wait 1.5 s, then 3 s.
            expect(getTimes.map((time) => time - startedAt)).toEqual([0, 271_500, 544_500]);
            expect(Date.now() - startedAt).toBe(814_500);
            expect(mocks.atomicReplace).not.toHaveBeenCalled();
            expect(mocks.rm).toHaveBeenCalledWith(expect.stringContaining('.traineddata.download-'), {force: true});
        });
    });
});

// The download contract is the verified file a consumer can use, including
// when another consumer stops waiting. Keep the filesystem and model real.
describe('verified model download publication', () => {
    let runtimeRoot: string;
    let files: typeof NodeFsPromises;
    let modelBytes: Buffer;
    let resourcesPathDescriptor: PropertyDescriptor | undefined;

    // Load each immutable fixture once, as in the slow-connection cases above.
    // Reading the 101 MB Latin fixture is preparation for the download test.
    const modelFixtures = {
        eng: readFileSync(join(tessdataFixtureRoot, 'eng.traineddata')),
        lat: readFileSync(join(tessdataFixtureRoot, 'lat.traineddata')),
    };

    beforeEach(async () => {
        vi.resetModules();
        vi.doUnmock('fs');
        vi.doUnmock('fs/promises');
        vi.doUnmock('@electron/utils/atomicReplace');
        files = await vi.importActual<typeof NodeFsPromises>('node:fs/promises');
        const {tmpdir} = await vi.importActual<typeof NodeOs>('node:os');
        runtimeRoot = await files.mkdtemp(join(tmpdir(), 'ocr-model-publication-'));
        modelBytes = modelFixtures.eng;
        mocks.app.isPackaged = true;
        mocks.app.getPath.mockReturnValue(runtimeRoot);
        mocks.getOcrRuntimePolicy.mockReturnValue({modelDownloadConcurrency: 3});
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

    async function expectVerifiedModel(code: 'eng' | 'lat' = 'eng') {
        const installed = await files.readFile(join(runtimeRoot, 'tessdata', `${code}.traineddata`));
        expect(createHash('sha256').update(installed).digest('hex')).toBe(OCR_LANGUAGE_MODEL_SHA256[code]);
        expect(await files.readdir(join(runtimeRoot, 'tessdata'))).toEqual([`${code}.traineddata`]);
    }

    it.each([
        {
            code: 'eng',
            source: 'eng',
        },
        {
            code: 'lat',
            source: 'script/Latin',
        },
    ] as const)('publishes pinned $code from $source, then uses it offline', async ({code, source}) => {
        modelBytes = modelFixtures[code];
        if (code === 'lat') {
            await files.mkdir(join(runtimeRoot, 'tessdata'));
            await files.copyFile(join(tessdataFixtureRoot, 'lat_dictionary.traineddata'), join(runtimeRoot, 'tessdata', 'lat.traineddata'));
        }
        let transientFailurePending = code === 'eng';
        vi.stubGlobal('fetch', async (url: string, init: RequestInit) => {
            if (
                url !==
                `https://raw.githubusercontent.com/tesseract-ocr/tessdata_best/e12c65a915945e4c28e237a9b52bc4a8f39a0cec/${source}.traineddata`
            ) {
                return new Response(null, {status: 404});
            }
            if (init.method === 'HEAD') {
                return new Response(null, {status: 200});
            }
            if (transientFailurePending) {
                transientFailurePending = false;
                return new Response(null, {status: 503});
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
        const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');

        const progress: IOcrModelDownloadProgress[] = [];
        await ensureTessdataLanguages([code], {onProgress: (update) => progress.push(update)});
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
                return new Response(null, {status: 200});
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
        const {ensureTessdataLanguages, getOcrLanguageModelStates} = await import('@electron/features/ocr/languageModels');
        const canceled = new AbortController();
        const firstProgress: IOcrModelDownloadProgress[] = [];
        const secondProgress: IOcrModelDownloadProgress[] = [];
        const first = ensureTessdataLanguages(['eng'], {
            signal: canceled.signal,
            onProgress: (update) => firstProgress.push(update),
        });
        const firstOutcome = first.catch((error) => error as Error);
        await started.promise;
        const second = ensureTessdataLanguages(['eng'], {onProgress: (update) => secondProgress.push(update)});
        expect((await getOcrLanguageModelStates()).find((language) => language.code === 'eng')?.state).toBe('downloading');
        canceled.abort();
        expect(await firstOutcome).toMatchObject({name: 'AbortError'});
        const progressAtCancel = [...firstProgress];
        deliverBody();

        await second;
        await expectVerifiedModel();
        expect(firstProgress).toEqual(progressAtCancel);
        expect(secondProgress[0]).toEqual(firstProgress.at(-1));
        expect(secondProgress.at(-1)?.receivedBytes).toBe(modelBytes.length);
    });

    it.each([false, true])('publishes a shared model despite a throwing listener (replay: %s)', async (throwOnReplay) => {
        const started = Promise.withResolvers<undefined>();
        let deliverBody = () => {};
        vi.stubGlobal('fetch', async (_url: string, init: RequestInit) => {
            if (init.method === 'HEAD') {
                return new Response(null, {status: 200});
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
        const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');
        const healthyProgress: IOcrModelDownloadProgress[] = [];
        const first = ensureTessdataLanguages(['eng'], {onProgress: (update) => healthyProgress.push(update)});
        await started.promise;
        const second = ensureTessdataLanguages(['eng'], {
            onProgress: (update) => {
                if (throwOnReplay || update.receivedBytes > 0) {
                    throw new Error('Listener failed');
                }
            },
        });
        const laterProgress: IOcrModelDownloadProgress[] = [];
        const third = ensureTessdataLanguages(['eng'], {onProgress: (update) => laterProgress.push(update)});
        const outcomes = Promise.allSettled([first, second, third]);
        await new Promise((resolve) => setImmediate(resolve));
        deliverBody();

        expect(await outcomes).toEqual(
            Array.from({length: 3}, () => ({
                status: 'fulfilled',
                value: undefined,
            })),
        );
        await expectVerifiedModel();
        expect(healthyProgress.at(-1)?.receivedBytes).toBe(modelBytes.length);
        expect(laterProgress.at(-1)?.receivedBytes).toBe(modelBytes.length);
    });

    it('leaves no usable model or staging file after a checksum mismatch', async () => {
        const changedBytes = Buffer.from(modelBytes);
        changedBytes[changedBytes.length - 1]! ^= 1;
        vi.stubGlobal('fetch', async (_url: string, init: RequestInit) =>
            init.method === 'HEAD' ? new Response(null, {status: 200}) : new Response(new Uint8Array(changedBytes)),
        );
        const {ensureTessdataLanguages} = await import('@electron/features/ocr/languageModels');

        await expect(ensureTessdataLanguages(['eng'])).rejects.toMatchObject({code: 'CHECKSUM_MISMATCH'});
        expect(await files.readdir(join(runtimeRoot, 'tessdata'))).toEqual([]);
    });
});
