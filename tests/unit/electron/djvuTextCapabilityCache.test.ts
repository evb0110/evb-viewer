import { afterAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { appendFile, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { tmpdir } from 'node:os';

const mocks = vi.hoisted(() => ({
    detectDjvuHasText: vi.fn(),
    beforeStat: vi.fn<() => void | Promise<void>>(),
}));

vi.mock('node:fs/promises', async (load) => {
    const actual = await load<typeof import('node:fs/promises')>();
    return {
        ...actual,
        stat: async (...args: Parameters<typeof actual.stat>) => {
            const gate = mocks.beforeStat();
            if (gate) {
                await gate;
            }
            return actual.stat(...args);
        },
    };
});

vi.mock('@electron/features/djvu/main/textSearch', () => ({ detectDjvuHasText: mocks.detectDjvuHasText }));

const temporaryDirectories: string[] = [];

function createDeferred<T>() {
    let resolve!: (value: T | PromiseLike<T>) => void;
    let reject!: (error: unknown) => void;
    const promise = new Promise<T>((resolvePromise, rejectPromise) => {
        resolve = resolvePromise;
        reject = rejectPromise;
    });
    return {
        promise,
        reject,
        resolve,
    };
}

function observeConsumerAdmission(signal: AbortSignal) {
    const admitted = createDeferred<void>();
    const addEventListener = signal.addEventListener.bind(signal);
    const listener = vi.spyOn(signal, 'addEventListener').mockImplementation((type, callback, options) => {
        addEventListener(type, callback, options);
        if (type === 'abort') {
            admitted.resolve();
        }
    });
    return { promise: admitted.promise, restore: () => listener.mockRestore() };
}

async function createSource(name: string, contents = 'djvu') {
    const directory = await mkdtemp(join(tmpdir(), 'evb-djvu-text-capability-'));
    temporaryDirectories.push(directory);
    const filePath = join(directory, name);
    await writeFile(filePath, contents);
    return filePath;
}

async function loadCacheModule() {
    vi.resetModules();
    return import('@electron/features/djvu/main/getCachedDjvuHasText');
}

describe('DjVu text capability cache', () => {
    beforeEach(() => {
        mocks.detectDjvuHasText.mockReset();
        mocks.beforeStat.mockReset();
    });

    afterAll(async () => {
        await Promise.all(
            temporaryDirectories.map((directory) =>
                rm(directory, {
                    force: true,
                    recursive: true,
                }),
            ),
        );
    });

    it('caches both capability outcomes and invalidates them when the source changes', async () => {
        const filePath = await createSource('mutable.djvu');
        mocks.detectDjvuHasText.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
        const { getCachedDjvuHasText } = await loadCacheModule();

        await expect(getCachedDjvuHasText(filePath)).resolves.toBe(false);
        await expect(getCachedDjvuHasText(filePath)).resolves.toBe(false);
        expect(mocks.detectDjvuHasText).toHaveBeenCalledTimes(1);

        await appendFile(filePath, '-with-text');

        await expect(getCachedDjvuHasText(filePath)).resolves.toBe(true);
        expect(mocks.detectDjvuHasText).toHaveBeenCalledTimes(2);
    });

    it('cancels only the departing consumer while another consumer still needs the scan', async () => {
        const filePath = await createSource('shared-cancel.djvu');
        const scan = createDeferred<boolean>();
        let sharedSignal: AbortSignal | undefined;
        mocks.detectDjvuHasText.mockImplementation((_path: string, signal: AbortSignal) => {
            sharedSignal = signal;
            return scan.promise;
        });
        const { getCachedDjvuHasText } = await loadCacheModule();
        const firstController = new AbortController();
        const secondController = new AbortController();

        const firstAdmission = observeConsumerAdmission(firstController.signal);
        const secondAdmission = observeConsumerAdmission(secondController.signal);
        const secondFingerprintStarted = createDeferred<void>();
        const secondFingerprint = createDeferred<void>();
        mocks.beforeStat.mockImplementationOnce(() => undefined).mockImplementationOnce(() => {
            secondFingerprintStarted.resolve();
            return secondFingerprint.promise;
        });
        const first = getCachedDjvuHasText(filePath, firstController.signal);
        const second = getCachedDjvuHasText(filePath, secondController.signal);
        const settled = Promise.allSettled([first, second]);
        const prematureSettlement = Promise.race([
            first.then(() => {
                throw new Error('First consumer settled before joining');
            }),
            second.then(() => {
                throw new Error('Second consumer settled before joining');
            }),
        ]);
        try {
            // Deliberately hold the second fingerprint until the first
            // consumer has joined, reproducing the original admission race.
            await Promise.race([
                Promise.all([firstAdmission.promise, secondFingerprintStarted.promise]),
                prematureSettlement,
            ]);
            expect(mocks.detectDjvuHasText).toHaveBeenCalledTimes(1);
            secondFingerprint.resolve();
            await Promise.race([secondAdmission.promise, prematureSettlement]);
            expect(mocks.detectDjvuHasText).toHaveBeenCalledTimes(1);
            firstController.abort();

            await expect(first).rejects.toMatchObject({ name: 'AbortError' });
            expect(sharedSignal?.aborted).toBe(false);
            scan.resolve(true);
            await expect(second).resolves.toBe(true);
        } finally {
            secondFingerprint.resolve();
            firstController.abort();
            secondController.abort();
            scan.resolve(true);
            await settled;
            firstAdmission.restore();
            secondAdmission.restore();
        }
    });
});
