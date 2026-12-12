import { afterAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { appendFile, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { tmpdir } from 'node:os';

const mocks = vi.hoisted(() => ({ detectDjvuHasText: vi.fn() }));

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

        await expect(getCachedDjvuHasText(filePath, undefined, undefined, { memoryAdmissionTimeoutMs: null })).resolves.toBe(false);
        await expect(getCachedDjvuHasText(filePath, undefined, undefined, { memoryAdmissionTimeoutMs: null })).resolves.toBe(false);
        expect(mocks.detectDjvuHasText).toHaveBeenCalledTimes(1);

        await appendFile(filePath, '-with-text');

        await expect(getCachedDjvuHasText(filePath, undefined, undefined, { memoryAdmissionTimeoutMs: null })).resolves.toBe(true);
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

        const first = getCachedDjvuHasText(filePath, firstController.signal, undefined, { memoryAdmissionTimeoutMs: null });
        const second = getCachedDjvuHasText(filePath, secondController.signal, undefined, { memoryAdmissionTimeoutMs: null });
        await vi.waitFor(() => expect(mocks.detectDjvuHasText).toHaveBeenCalledTimes(1));
        firstController.abort();

        await expect(first).rejects.toMatchObject({ name: 'AbortError' });
        expect(sharedSignal?.aborted).toBe(false);
        scan.resolve(true);
        await expect(second).resolves.toBe(true);
    });

    it('forwards memoryAdmissionTimeoutMs without joining an unbounded background scan', async () => {
        const filePath = await createSource('bounded-vs-unbounded.djvu');
        const backgroundScan = createDeferred<boolean>();
        const interactiveScan = createDeferred<boolean>();
        mocks.detectDjvuHasText.mockImplementationOnce(() => backgroundScan.promise).mockImplementationOnce(() => interactiveScan.promise);
        const { getCachedDjvuHasText } = await loadCacheModule();

        const background = getCachedDjvuHasText(filePath, undefined, undefined, { memoryAdmissionTimeoutMs: null });
        await vi.waitFor(() => expect(mocks.detectDjvuHasText).toHaveBeenCalledTimes(1));
        const interactive = getCachedDjvuHasText(filePath, undefined, undefined, { memoryAdmissionTimeoutMs: 20_000 });
        await vi.waitFor(() => expect(mocks.detectDjvuHasText).toHaveBeenCalledTimes(2));
        expect(mocks.detectDjvuHasText.mock.calls[0]?.[3]).toEqual({ memoryAdmissionTimeoutMs: null });
        expect(mocks.detectDjvuHasText.mock.calls[1]?.[3]).toEqual({ memoryAdmissionTimeoutMs: 20_000 });

        interactiveScan.reject(new Error('low-memory-timeout'));
        await expect(interactive).rejects.toThrow('low-memory-timeout');

        backgroundScan.resolve(true);
        await expect(background).resolves.toBe(true);
    });
});
