import { createHash } from 'node:crypto';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { contentWitness, contentWitnessSync, createContentHasher } from '@document-store/contentWitness';

const BLOCK = 64 * 1024;
const READ = 4 * 1024 * 1024;

const bytesOf = (size: number) => Uint8Array.from({ length: size }, (_, index) => (index * 31 + (index >>> 9)) & 0xff);

/** The `content-v2` chain written out from its definition: SHA-256 over each 64 KiB block, prefixed by the previous digest. */
function reference(bytes: Uint8Array) {
    let digest = Buffer.alloc(0);
    for (let block = 0; block < bytes.byteLength; block += BLOCK) {
        digest = createHash('sha256')
            .update(digest)
            .update(bytes.subarray(block, block + BLOCK))
            .digest();
    }
    return `content-v2:${bytes.byteLength}:${digest.toString('hex')}`;
}

async function fed(bytes: Uint8Array, chunk: number) {
    const hasher = createContentHasher();
    for (let offset = 0; offset < bytes.byteLength; offset += chunk) {
        await hasher.update(bytes.subarray(offset, offset + chunk));
    }
    return hasher.finish();
}

/** Hides Node `crypto` from the witness, so it hashes with `crypto.subtle` or, without that too, pure JS. */
function useBackend(backend: 'node' | 'subtle' | 'pure-js') {
    if (backend === 'node') {
        return;
    }
    const builtin = process.getBuiltinModule.bind(process);
    vi.spyOn(process, 'getBuiltinModule').mockImplementation(((id: string) =>
        id === 'node:crypto' ? undefined : builtin(id)) as typeof process.getBuiltinModule);
    if (backend === 'pure-js') {
        vi.stubGlobal('crypto', undefined);
        return;
    }
    return vi.spyOn(crypto.subtle, 'digest');
}

const SIZES = {
    empty: 0,
    'one byte': 1,
    'one byte short of a block': BLOCK - 1,
    'exactly one block': BLOCK,
    'one byte past a block': BLOCK + 1,
    'exactly one read': READ,
    'several reads and a partial block': READ * 2 + BLOCK * 3 + 7,
};
const CHUNKS = [1000, BLOCK - 1, BLOCK, BLOCK + 1, 7919 * 13, READ + 3];

describe('contentWitness short-read guard', () => {
    it('throws the exact short-read error when the reader ends early', async () => {
        await expect(contentWitness(100, async () => new Uint8Array(42))).rejects.toThrow('Content ended at 42 of 100 bytes');
        expect(() => contentWitnessSync(100, () => new Uint8Array(42))).toThrow('Content ended at 42 of 100 bytes');
    });
});

describe('contentWitness EOF boundaries', () => {
    const bytes = new Uint8Array(READ);

    it.each([
        ['sync', 0],
        ['sync', READ],
        ['async', 0],
        ['async', READ],
    ])('stops the %s reader at EOF for %i bytes', async (method, size) => {
        const read = vi.fn((offset: number, length: number) => {
            if (length === 0) {
                throw new Error('Zero-length read at EOF');
            }
            return bytes.subarray(offset, offset + length);
        });

        const witness =
            method === 'sync' ? contentWitnessSync(size, read) : await contentWitness(size, async (offset, length) => read(offset, length));
        expect(witness).toBe(reference(bytes.subarray(0, size)));
        expect(read.mock.calls).toEqual(size === 0 ? [] : [[0, READ]]);
    });
});

describe.each(['node', 'subtle', 'pure-js'] as const)('content-v2 on %s SHA-256', (backend) => {
    afterEach(() => {
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it.each(Object.entries(SIZES))('names %s the same read back or fed in order, in chunks of any size', async (_label, size) => {
        const bytes = bytesOf(size);
        const expected = reference(bytes);
        const subtle = useBackend(backend);
        expect(await contentWitness(size, async (offset, length) => bytes.subarray(offset, offset + length))).toBe(expected);
        if (backend !== 'subtle') {
            expect(contentWitnessSync(size, (offset, length) => bytes.subarray(offset, offset + length))).toBe(expected);
        }
        for (const chunk of CHUNKS.filter((length) => size / length < 300)) {
            expect(await fed(bytes, chunk), `chunks of ${chunk}`).toBe(expected);
        }
        expect((subtle?.mock.calls.length ?? 0) > 0).toBe(backend === 'subtle' && size > 0);
    });

    it('names chunks that straddle block edges unevenly, and empty chunks change nothing', async () => {
        const bytes = bytesOf(BLOCK * 3 + 11);
        useBackend(backend);
        const hasher = createContentHasher();
        let offset = 0;
        for (const length of [0, 3, BLOCK - 3, 0, 1, BLOCK * 2 - 2, 9, 0]) {
            await hasher.update(bytes.subarray(offset, offset + length));
            offset += length;
        }
        await hasher.update(bytes.subarray(offset));
        expect(await hasher.finish()).toBe(reference(bytes));
    });

    it('resumes from a 64 KiB prefix checkpoint with byte-identical output across appends', async () => {
        const base = bytesOf(BLOCK * 3 + 19);
        const append1 = bytesOf(512);
        const append2 = bytesOf(BLOCK + 37);
        const combined1 = new Uint8Array(base.byteLength + append1.byteLength);
        combined1.set(base, 0);
        combined1.set(append1, base.byteLength);
        const combined2 = new Uint8Array(combined1.byteLength + append2.byteLength);
        combined2.set(combined1, 0);
        combined2.set(append2, combined1.byteLength);

        useBackend(backend);
        const first = createContentHasher();
        await first.update(base);
        expect(await first.finish()).toBe(reference(base));
        const cp1 = first.checkpoint();
        expect(cp1?.offset).toBe(BLOCK * 3);

        const second = createContentHasher(cp1!);
        await second.update(combined1.subarray(cp1!.offset));
        expect(await second.finish()).toBe(reference(combined1));
        const cp2 = second.checkpoint();
        expect(cp2?.offset).toBe(BLOCK * 3);

        const third = createContentHasher(cp2!);
        await third.update(combined2.subarray(cp2!.offset));
        expect(await third.finish()).toBe(reference(combined2));
        expect(third.checkpoint()?.offset).toBe(BLOCK * 4);
    });
});

describe('content-v2 hashing that fails', () => {
    afterEach(() => vi.restoreAllMocks());

    it("rejects with the reader's own error, such as an abort, and hashes nothing more", async () => {
        const abort = new DOMException('The copy was canceled', 'AbortError');
        const read = vi.fn(async (offset: number, length: number) => {
            if (offset > 0) {
                throw abort;
            }
            return bytesOf(length);
        });
        await expect(contentWitness(READ + 1, read)).rejects.toBe(abort);
        expect(read).toHaveBeenCalledTimes(2);
    });

    it('rejects a fed chunk when the hash itself fails', async () => {
        const failure = new Error('digest unavailable');
        const builtin = process.getBuiltinModule.bind(process);
        vi.spyOn(process, 'getBuiltinModule').mockImplementation(((id: string) =>
            id === 'node:crypto' ? undefined : builtin(id)) as typeof process.getBuiltinModule);
        vi.spyOn(crypto.subtle, 'digest').mockRejectedValue(failure);
        const hasher = createContentHasher();
        await expect(hasher.update(bytesOf(BLOCK))).rejects.toBe(failure);
    });
});
