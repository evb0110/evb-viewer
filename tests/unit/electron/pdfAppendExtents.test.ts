import * as fs from 'node:fs';
import {
    closeSync,
    ftruncateSync,
    linkSync,
    openSync,
    readFileSync,
    renameSync,
    symlinkSync,
    utimesSync,
    writeFileSync,
    writeSync,
} from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    APPEND_EXTENT_MAX_TAIL_BYTES,
    AppendExtentSink,
    AppendExtentUnsupportedError,
    openAppendExtentChain,
    readExtentWitness,
    readExtentWitnessAsync,
    type IAppendExtentManifest,
} from '@node-runtime/pdfAppendExtents';
import { isForcedCloneCapabilityMiss } from '@node-runtime/pdfPageOpsWasmRunner';
import { runtimeConfig } from '@electron/runtimeConfig';

vi.mock('node:fs', { spy: true });

const FIVE_GIB = 5 * 1024 * 1024 * 1024;

it('defaults to append extents on Linux and honors the explicit off switch', () => {
    try {
        vi.stubEnv('EVB_OPTIMIZE_APPEND_EXTENTS', undefined);
        expect(runtimeConfig.optimizeAppendExtents).toBe(process.platform === 'linux' ? 'pilot' : 'off');
        vi.stubEnv('EVB_OPTIMIZE_APPEND_EXTENTS', 'off');
        expect(runtimeConfig.optimizeAppendExtents).toBe('off');
    } finally {
        vi.unstubAllEnvs();
    }
});

describe('append extent chain', () => {
    let root: string;

    beforeEach(async () => {
        root = await mkdtemp(join(tmpdir(), 'append-extents-'));
    });

    afterEach(async () => {
        vi.mocked(fs.writeSync).mockRestore();
        await rm(root, { recursive: true, force: true });
    });

    function file(name: string, bytes: string | Uint8Array) {
        const path = join(root, name);
        writeFileSync(path, bytes);
        return path;
    }

    function manifest(...paths: string[]): IAppendExtentManifest {
        return { segments: paths.map((path) => ({ path, witness: readExtentWitness(path) })) };
    }

    function readAll(chain: ReturnType<typeof openAppendExtentChain>, position: number, length: number) {
        const target = new Uint8Array(length);
        const read = chain.read(target, 0, length, position);
        return Buffer.from(target.subarray(0, read)).toString('latin1');
    }

    it('reads exact bytes across every join and clamps at the logical end', () => {
        const chain = openAppendExtentChain(manifest(file('base', 'BASE-'), file('t1', 'one-'), file('t2', 'two-'), file('t3', 'three')));
        try {
            expect(chain.length).toBe(18);
            expect(readAll(chain, 0, 18)).toBe('BASE-one-two-three');
            expect(readAll(chain, 3, 9)).toBe('E-one-two');
            expect(readAll(chain, 13, 100)).toBe('three');
            expect(readAll(chain, 18, 4)).toBe('');
            expect(() => chain.read(new Uint8Array(1), 0, 1, -1)).toThrow('nonnegative safe integer');
            expect(() => chain.read(new Uint8Array(1), 0, 1, Number.MAX_SAFE_INTEGER)).toThrow('safe integer limit');
        } finally {
            chain.close();
        }
    });

    it('addresses a sparse base past 4 GiB with safe-integer offsets', () => {
        const base = join(root, 'sparse-base');
        const fd = openSync(base, 'w');
        ftruncateSync(fd, FIVE_GIB);
        writeSync(fd, Buffer.from('END'), 0, 3, FIVE_GIB - 3);
        closeSync(fd);
        const chain = openAppendExtentChain(manifest(base, file('tail', 'TAIL')));
        try {
            expect(chain.length).toBe(FIVE_GIB + 4);
            expect(readAll(chain, FIVE_GIB - 3, 7)).toBe('ENDTAIL');
            expect(readAll(chain, 4 * 1024 * 1024 * 1024 + 7, 2)).toBe('\0\0');
        } finally {
            chain.close();
        }
    });

    it('fails a read whose component ends before its witnessed length instead of zero-filling', () => {
        const tail = file('tail', 'TAIL');
        const chain = openAppendExtentChain(manifest(file('base', 'BASE'), tail));
        try {
            const fd = openSync(tail, 'r+');
            ftruncateSync(fd, 2);
            closeSync(fd);
            expect(() => chain.read(new Uint8Array(8), 0, 8, 0)).toThrow('ended before its witnessed length');
            expect(() => chain.assertUnchanged()).toThrow('changed on disk');
        } finally {
            chain.close();
        }
    });

    it('refuses a same-size replacement and an in-place rewrite that restores mtime, even after cached reads', () => {
        const base = file('base', 'BASE-BYTES');
        const restoredSeconds = 1_700_000_000;
        utimesSync(base, restoredSeconds, restoredSeconds);
        const expected = manifest(base);
        const chain = openAppendExtentChain(expected);
        expect(readAll(chain, 0, 10)).toBe('BASE-BYTES');

        writeFileSync(base, 'EVIL-BYTES');
        utimesSync(base, restoredSeconds, restoredSeconds);
        const current = readExtentWitness(base);
        expect(current.mtimeNs).toBe(expected.segments[0]!.witness.mtimeNs);
        // Model two writes within one filesystem clock tick even on high-resolution hosts.
        expected.segments[0]!.witness.ctimeNs = current.ctimeNs;
        expect(() => chain.assertUnchanged()).toThrow('changed on disk');
        chain.close();
        expect(() => openAppendExtentChain(expected)).toThrow('changed on disk');

        const replaced = file('base-replaced', 'BASE-BYTES');
        const second = manifest(replaced);
        renameSync(file('same-size', 'OTHER-BYTE'), replaced);
        expect(() => openAppendExtentChain(second)).toThrow('changed on disk');
    });

    it('uses the same main and worker witness for a sparse PDF and detects a middle edit within one tick', async () => {
        const path = file('large', '');
        const fd = openSync(path, 'r+');
        try {
            ftruncateSync(fd, FIVE_GIB);
            const witness = await readExtentWitnessAsync(path);
            expect(witness).toEqual(readExtentWitness(path));
            writeSync(fd, Buffer.from('X'), 0, 1, FIVE_GIB / 2);
            const now = await readExtentWitnessAsync(path);
            const sameTick = { ...witness, mtimeNs: now.mtimeNs, ctimeNs: now.ctimeNs };
            expect(() => openAppendExtentChain({ segments: [{ path, witness: sameTick }] })).toThrow('changed on disk');
        } finally {
            closeSync(fd);
        }
    });

    it('rejects aliased segments, hard-linked tails and symlink substitutions', () => {
        const base = file('base', 'BASE');
        const tail = file('tail', 'TAIL');
        expect(() => openAppendExtentChain(manifest(base, base))).toThrow('aliases another segment');

        linkSync(tail, join(root, 'tail-link'));
        expect(() => openAppendExtentChain(manifest(base, tail))).toThrow('exactly one link');

        const real = file('real', 'REAL');
        const witness = readExtentWitness(real);
        const link = join(root, 'link');
        symlinkSync(real, link);
        expect(() => openAppendExtentChain({ segments: [{ path: link, witness }] })).toThrow();
    });
});

describe('append extent sink', () => {
    let root: string;

    beforeEach(async () => {
        root = await mkdtemp(join(tmpdir(), 'append-extent-sink-'));
    });

    afterEach(async () => {
        vi.mocked(fs.writeSync).mockRestore();
        await rm(root, { recursive: true, force: true });
    });

    function prefix(text: string) {
        const path = join(root, 'base');
        writeFileSync(path, text);
        return openAppendExtentChain({ segments: [{ path, witness: readExtentWitness(path) }] });
    }

    it('stores writes at the prefix end in a tail, reads back across the join and seals its witness', () => {
        const chain = prefix('PREFIX');
        const tailPath = join(root, 'tail');
        const sink = new AppendExtentSink(chain.length, chain, tailPath);
        sink.write(Buffer.from(''), 6);
        expect(fs.existsSync(tailPath)).toBe(false);
        sink.write(Buffer.from('rev-1'), 6);
        sink.write(Buffer.from('R'), 6);
        sink.write(Buffer.from('+2'), 11);
        const view = new Uint8Array(9);
        sink.readExact(view, 4);
        expect(Buffer.from(view).toString()).toBe('IXRev-1+2');
        expect(() => sink.readExact(new Uint8Array(2), 12)).toThrow('past its end');
        const sealed = sink.seal();
        expect(sealed).toEqual({ path: tailPath, witness: readExtentWitness(tailPath) });
        expect(readFileSync(tailPath, 'utf8')).toBe('Rev-1+2');
        expect((fs.statSync(tailPath).mode & 0o777).toString(8)).toBe('600');
        chain.close();
    });

    it('leaves writes before the prefix, holes and oversized tails to the ordinary replay', () => {
        const chain = prefix('PREFIX');
        const sink = new AppendExtentSink(chain.length, chain, join(root, 'tail'));
        expect(() => sink.write(Buffer.from('x'), 5)).toThrow(AppendExtentUnsupportedError);
        expect(() => sink.write(Buffer.from('x'), 7)).toThrow(AppendExtentUnsupportedError);
        expect(() => sink.write(new Uint8Array(APPEND_EXTENT_MAX_TAIL_BYTES + 1), 6)).toThrow(AppendExtentUnsupportedError);
        expect(fs.existsSync(join(root, 'tail'))).toBe(false);
        sink.discard();
        chain.close();
    });

    it('completes a progressing short write and fails zero progress or a full disk, then removes the tail', async () => {
        const chain = prefix('PREFIX');
        const tailPath = join(root, 'tail');
        const { writeSync: real } = await vi.importActual<typeof fs>('node:fs');
        const shortWrites = vi.mocked(fs.writeSync);
        shortWrites.mockImplementationOnce(((fd: number, buffer: Uint8Array, offset: number, _length: number, position: number) =>
            real(fd, buffer, offset, 2, position)) as typeof writeSync);
        const sink = new AppendExtentSink(chain.length, chain, tailPath);
        sink.write(Buffer.from('abcdef'), 6);
        expect(readFileSync(tailPath, 'utf8')).toBe('abcdef');

        shortWrites.mockImplementationOnce((() => 0) as typeof writeSync);
        expect(() => sink.write(Buffer.from('g'), 12)).toThrow('made no progress');
        shortWrites.mockImplementationOnce((() => {
            throw Object.assign(new Error('ENOSPC: no space left on device'), { code: 'ENOSPC' });
        }) as typeof writeSync);
        expect(() => sink.write(Buffer.from('g'), 12)).toThrow(expect.objectContaining({ code: 'io', name: 'AppendExtentError' }));
        sink.discard();
        expect(fs.existsSync(tailPath)).toBe(false);
        chain.close();
    });

    it('refuses to create a tail over an existing entry', () => {
        const chain = prefix('PREFIX');
        const tailPath = join(root, 'tail');
        writeFileSync(tailPath, 'not ours');
        const sink = new AppendExtentSink(chain.length, chain, tailPath);
        expect(() => sink.write(Buffer.from('x'), 6)).toThrow('Failed to create an append extent');
        sink.discard();
        expect(readFileSync(tailPath, 'utf8')).toBe('not ours');
        chain.close();
    });
});

describe('forced clone routing', () => {
    it('routes only capability misses to append extents', () => {
        const miss = (code: string, sourceDev = 1n, stageDev = 1n) =>
            isForcedCloneCapabilityMiss(Object.assign(new Error(code), { code }), sourceDev, stageDev);
        expect(miss('ENOTSUP')).toBe(true);
        expect(miss('EOPNOTSUPP')).toBe(true);
        expect(miss('ENOSYS')).toBe(true);
        expect(miss('EXDEV', 1n, 2n)).toBe(true);
        expect(miss('EXDEV')).toBe(false);
        for (const fatal of ['EIO', 'EACCES', 'EPERM', 'ENOSPC', 'EDQUOT', 'EEXIST']) {
            expect(miss(fatal)).toBe(false);
        }
        expect(isForcedCloneCapabilityMiss(new Error('no code'), 1n, 2n)).toBe(false);
    });
});
