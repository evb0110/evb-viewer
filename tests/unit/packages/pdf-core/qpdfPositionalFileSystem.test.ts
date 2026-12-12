import { describe, expect, it, vi } from 'vitest';
import {
    type IQpdfEmscriptenFs,
    type IQpdfFileStream,
    type IQpdfFsNode,
    type TQpdfMountEntry,
    mountQpdfPositionalFileSystem,
    QPDF_FS_ERRNO,
    QpdfFsHostError,
} from '@pdf-core/qpdfPositionalFileSystem';

interface ITestMountNode extends IQpdfFsNode {
    node_ops: {
        lookup(parent: IQpdfFsNode, name: string): ITestMountNode;
        getattr(node: IQpdfFsNode): { size: number; mtimeMs: number };
        setattr(node: IQpdfFsNode, attr: { size: bigint }): void;
        unlink(): never;
    };
    stream_ops: {
        read(stream: IQpdfFileStream, buffer: Uint8Array, offset: number, length: number, at: bigint): number;
        write(stream: IQpdfFileStream, buffer: Uint8Array, offset: number, length: number, at: bigint): number;
        llseek(stream: IQpdfFileStream, offset: bigint, whence: number): number;
    };
}

class GuestErrno extends Error {
    readonly errno: number;

    constructor(errno: number) {
        super(`Guest errno ${errno}`);
        this.errno = errno;
    }
}

function mountEntry(entry: TQpdfMountEntry) {
    let root: ITestMountNode | undefined;
    let id = 0;
    const fs = {
        mkdirTree: vi.fn(),
        createNode: (_parent, _name, mode) => ({ id: ++id, mode, node_ops: {}, stream_ops: {} }),
        mount: (type) => {
            root = type.mount() as ITestMountNode;
        },
        unmount: vi.fn(),
        ErrnoError: GuestErrno,
    } satisfies IQpdfEmscriptenFs;
    const mount = mountQpdfPositionalFileSystem(fs, { mountpoint: '/fixture', entries: [entry] });
    const node = root!.node_ops.lookup(root!, entry.name);
    return { mount, node, ops: node.stream_ops, attrs: () => node.node_ops.getattr(node), unmount: fs.unmount };
}

describe('qpdf positional mount', () => {
    const far = 5n * 1024n ** 3n + 13n;
    const stream = { path: '/fixture/input.pdf', position: Number(far) };

    it('seeks with signed SET, CUR, and END offsets past 2 GiB without extending the file', () => {
        const { ops, attrs } = mountEntry({ name: 'input.pdf', source: { length: Number(far), readAt: vi.fn() } });
        expect(ops.llseek(stream, far + 7n, 0)).toBe(5_368_709_140);
        expect(ops.llseek(stream, -11n, 1)).toBe(5_368_709_122);
        expect(ops.llseek(stream, 9n, 2)).toBe(5_368_709_142);
        expect(attrs().size).toBe(5_368_709_133);
    });

    it.each([
        [2n ** 53n, 0],
        [-(2n ** 53n), 1],
        [BigInt(Number.MAX_SAFE_INTEGER), 2],
        [-1n, 0],
        [0n, 3],
    ])('rejects offset %s with whence %s when the offset, result or origin is invalid', (offset, whence) => {
        const { ops } = mountEntry({ name: 'input.pdf', source: { length: Number(far), readAt: vi.fn() } });
        expect(() => ops.llseek(stream, offset, whence)).toThrow(expect.objectContaining({ errno: QPDF_FS_ERRNO.EINVAL }));
    });

    it('bounds reads to the declared size, returns early short reads, and bypasses host I/O at EOF', () => {
        const readAt = vi.fn((view: Uint8Array, _at: number) => {
            expect(view.byteLength).toBe(3);
            view.set([8, 9]);
            return 2;
        });
        const { ops, attrs, node } = mountEntry({ name: 'input.pdf', mtimeMs: 123, source: { length: Number(far) + 3, readAt } });
        const buffer = new Uint8Array(8).fill(0xff);

        expect(ops.read(stream, buffer, 2, 6, far)).toBe(2);
        expect([...buffer]).toEqual([255, 255, 8, 9, 255, 255, 255, 255]);
        expect(ops.read(stream, buffer, 0, 8, far + 3n)).toBe(0);
        expect(readAt).toHaveBeenCalledExactlyOnceWith(expect.any(Uint8Array), Number(far));
        expect(attrs()).toMatchObject({ size: Number(far) + 3, mtimeMs: 123 });
        expect(node.mode & 0o777).toBe(0o444);
        expect(() => ops.write(stream, buffer, 0, 1, far)).toThrow(expect.objectContaining({ errno: QPDF_FS_ERRNO.EPERM }));
    });

    it('maps a host read failure and an impossible observed count to guest EIO', () => {
        const readAt = vi
            .fn()
            .mockImplementationOnce(() => {
                throw new Error('cache fill failed');
            })
            .mockReturnValueOnce(5);
        const { ops } = mountEntry({ name: 'input.pdf', source: { length: 4, readAt } });
        const buffer = new Uint8Array(4);
        for (const _ of [0, 1]) {
            expect(() => ops.read(stream, buffer, 0, 4, 0n)).toThrow(expect.objectContaining({ errno: QPDF_FS_ERRNO.EIO }));
        }
    });

    it('publishes length only after successful stage writes and truncation', () => {
        const full = new QpdfFsHostError(QPDF_FS_ERRNO.ENOSPC, 'full');
        const writeAt = vi.fn().mockImplementationOnce(() => {
            throw full;
        });
        const truncate = vi.fn().mockImplementationOnce(() => {
            throw full;
        });
        const { mount, node, ops, attrs, unmount } = mountEntry({
            name: '0.pdf',
            stage: { length: 4, readAt: vi.fn(), writeAt, truncate },
        });
        const bytes = Uint8Array.of(0, 42, 43, 0);

        expect(() => ops.write(stream, bytes, 1, 2, far)).toThrow(expect.objectContaining({ errno: QPDF_FS_ERRNO.ENOSPC }));
        expect(attrs().size).toBe(4);
        expect(ops.write(stream, bytes, 1, 2, far)).toBe(2);
        expect(writeAt).toHaveBeenLastCalledWith(Uint8Array.of(42, 43), Number(far));
        expect(attrs().size).toBe(Number(far) + 2);
        expect(() => node.node_ops.setattr(node, { size: far + 20n })).toThrow(expect.objectContaining({ errno: QPDF_FS_ERRNO.ENOSPC }));
        expect(mount.lengthOf('0.pdf')).toBe(Number(far) + 2);
        node.node_ops.setattr(node, { size: 0n });
        expect(mount.lengthOf('0.pdf')).toBe(0);
        expect(() => node.node_ops.unlink()).toThrow(expect.objectContaining({ errno: QPDF_FS_ERRNO.EPERM }));
        mount.unmount();
        mount.unmount();
        expect(unmount).toHaveBeenCalledExactlyOnceWith('/fixture');
    });
});
