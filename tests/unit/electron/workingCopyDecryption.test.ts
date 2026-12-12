import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import fsPromises from 'node:fs/promises';
import { mkdtemp, readFile, readdir, rm, stat, writeFile } from 'fs/promises';
import { dirname, join } from 'node:path';
import { tmpdir } from 'node:os';
import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import { markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';

const mocks = vi.hoisted(() => ({
    run: vi.fn(),
    write: vi.fn<(path: unknown, data: unknown) => void>(),
    beforeOutputStat: undefined as (() => void) | undefined,
    root: '',
}));

vi.mock('electron', () => ({ app: { getPath: () => mocks.root } }));
vi.mock('@electron/features/page-ops/public/nativePageOpsPath', () => ({ resolveNativePageOpsPath: () => '/mock/evb-pdf-page-ops.wasm' }));
vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({ runDesktopPageOpsWasm: mocks.run }));
vi.mock('fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof import('fs/promises')>();
    return {
        ...actual,
        writeFile: (...args: Parameters<typeof actual.writeFile>) => {
            mocks.write(args[0], args[1]);
            return actual.writeFile(...args);
        },
        appendFile: (...args: Parameters<typeof actual.appendFile>) => {
            mocks.write(args[0], args[1]);
            return actual.appendFile(...args);
        },
        stat: (path: string) => {
            if (path.endsWith('/decrypted.pdf')) {
                mocks.beforeOutputStat?.();
            }
            return actual.stat(path);
        },
    };
});

const { decryptWorkingCopyWithWriter, encodePdfPasswordBytes } = await import('@electron/file-access/workingCopyDecryption');
const sourceBytes = '%PDF-1.7\n/Encrypt\n';
const plainBytes = '%PDF-1.7\nplain\n';
const rewritten = { outcome: 'rewritten', wasEncrypted: true, revision: 6 } as const;

describe('working-copy PDF decryption', () => {
    let sourcePath: string;

    beforeEach(async () => {
        mocks.run.mockReset();
        mocks.write.mockClear();
        mocks.beforeOutputStat = undefined;
        mocks.root = await mkdtemp(join(tmpdir(), 'evb-pdf-decrypt-test-'));
        sourcePath = join(mocks.root, 'working-copy.pdf');
        await writeFile(sourcePath, sourceBytes);
    });

    afterEach(async () => {
        vi.restoreAllMocks();
        await rm(mocks.root, { force: true, recursive: true });
    });

    it('writes no password file, receipt, or canary bytes while the request is pending', async () => {
        const canary = 'PW09a-canary-é\0\n\r';
        const expected = Buffer.from(canary);
        const writes = [
            vi.spyOn(fs, 'writeFileSync'),
            vi.spyOn(fs, 'appendFileSync'),
            vi.spyOn(fsPromises, 'writeFile'),
            vi.spyOn(fsPromises, 'appendFile'),
        ];
        const posted = Promise.withResolvers<TDesktopPageOpsRequest<'decrypt'>>();
        const reply = Promise.withResolvers<typeof rewritten>();
        mocks.run.mockImplementation(async (_path: string, request: TDesktopPageOpsRequest<'decrypt'>) => {
            posted.resolve(request);
            return reply.promise;
        });
        const canaryBytes = encodePdfPasswordBytes(canary);
        const request = decryptWorkingCopyWithWriter(sourcePath, canaryBytes);
        const { outputPath, passwordBytes } = await posted.promise;
        const scratch = dirname(outputPath);
        try {
            expect(passwordBytes).toEqual(new Uint8Array(expected));
            const entries = await readdir(scratch, { recursive: true, withFileTypes: true });
            expect(entries.length).toBeGreaterThan(0);
            for (const entry of entries) {
                expect(entry.name).not.toMatch(/password\.txt|--password-file|\.decrypt\.json/u);
                if (entry.isFile()) {
                    expect((await readFile(join(entry.parentPath, entry.name))).includes(expected)).toBe(false);
                }
            }
            await fsPromises.writeFile(outputPath, plainBytes);
        } finally {
            reply.resolve(rewritten);
        }
        await expect(request).resolves.toEqual({ outcome: 'decrypted', wasEncrypted: true, revision: 6 });
        canaryBytes.fill(0);

        expect(mocks.write.mock.calls.some(([path]) => typeof path === 'string' && path.startsWith(scratch))).toBe(true);
        const observedWrites = [...mocks.write.mock.calls];
        for (const spy of writes) {
            for (const [path, data] of spy.mock.calls) {
                observedWrites.push([path, data]);
            }
        }
        for (const [path, data] of observedWrites) {
            expect(String(path)).not.toMatch(/password\.txt|--password-file|\.decrypt\.json/u);
            if (typeof data === 'string' || data instanceof Uint8Array) {
                expect(Buffer.from(data).includes(expected)).toBe(false);
            }
        }
        await expect(readFile(sourcePath, 'utf8')).resolves.toBe(plainBytes);
        await expect(stat(scratch)).rejects.toMatchObject({ code: 'ENOENT' });
        expect(passwordBytes?.every((byte) => byte === 0)).toBe(true);
    });

    it.each([
        { password: undefined, expected: undefined },
        { password: '', expected: [] },
        { password: 'λ雪', expected: [0xce, 0xbb, 0xe9, 0x9b, 0xaa] },
        { password: 'a\0\r\nb\r', expected: [97, 0, 13, 10, 98, 13] },
        { password: 'x'.repeat(4095), expected: Array<number>(4095).fill(120) },
    ])('preserves the exact password bytes (case %#) and leaves a plain source intact', async ({ password, expected }) => {
        await writeFile(sourcePath, plainBytes);
        const bytes = password === undefined ? undefined : encodePdfPasswordBytes(password);
        mocks.run.mockImplementation(async (_path: string, request: TDesktopPageOpsRequest<'decrypt'>) => {
            expect(request.passwordBytes).toEqual(expected === undefined ? undefined : Uint8Array.from(expected));
            return { outcome: 'opened', wasEncrypted: false, revision: null };
        });
        try {
            await expect(decryptWorkingCopyWithWriter(sourcePath, bytes)).resolves.toEqual({
                outcome: 'plain',
                wasEncrypted: false,
                revision: null,
            });
            await expect(readFile(sourcePath, 'utf8')).resolves.toBe(plainBytes);
        } finally {
            bytes?.fill(0);
        }
    });

    it('rejects oversized UTF-8 before allocating decrypt scratch', async () => {
        expect(() => encodePdfPasswordBytes('é'.repeat(2048))).toThrow(/4095-byte limit/u);
        await expect(decryptWorkingCopyWithWriter(sourcePath, new Uint8Array(4096))).rejects.toThrow(/4095-byte limit/u);
        expect(mocks.run).not.toHaveBeenCalled();
        await expect(readdir(mocks.root)).resolves.toEqual(['working-copy.pdf']);
    });

    it.each([
        ['needs-password', 'needs-password'],
        ['unsupported-filter', 'unsupported'],
    ])('maps %s to %s and preserves the source', async (code, outcome) => {
        mocks.run.mockRejectedValueOnce(Object.assign(new Error('decrypt refused'), { code }));
        await expect(decryptWorkingCopyWithWriter(sourcePath)).resolves.toEqual({ outcome, wasEncrypted: true, revision: null });
        await expect(readFile(sourcePath, 'utf8')).resolves.toBe(sourceBytes);
        await expect(readdir(mocks.root)).resolves.toEqual(['working-copy.pdf']);
    });

    it('preserves the native too-large outcome for the document-open caller', async () => {
        mocks.run.mockRejectedValueOnce(Object.assign(new Error('Encrypted PDF exceeds the decrypt size limit'), { code: 'too-large' }));
        await expect(decryptWorkingCopyWithWriter(sourcePath)).rejects.toMatchObject({
            name: 'PdfDecryptTooLargeError',
            outcome: 'too-large',
        });
        await expect(readFile(sourcePath, 'utf8')).resolves.toBe(sourceBytes);
    });

    it('leaves the source intact when aborted during publication checks', async () => {
        const controller = new AbortController();
        const reason = new Error('cancel before replacement');
        mocks.run.mockImplementation(async (_path: string, { outputPath }: TDesktopPageOpsRequest<'decrypt'>) => {
            await writeFile(outputPath, plainBytes);
            return rewritten;
        });
        mocks.beforeOutputStat = () => controller.abort(reason);

        await expect(decryptWorkingCopyWithWriter(sourcePath, undefined, controller.signal)).rejects.toBe(reason);
        await expect(readFile(sourcePath, 'utf8')).resolves.toBe(sourceBytes);
        await expect(readdir(mocks.root)).resolves.toEqual(['working-copy.pdf']);
    });

    it.each([undefined, 'needs-password'])('quarantines scratch on unproven exit (native code %s)', async (code) => {
        const exit = Promise.withResolvers<boolean>();
        let scratch = '';
        mocks.run.mockImplementation(
            async (
                _path: string,
                { outputPath }: TDesktopPageOpsRequest<'decrypt'>,
                options: { onTerminationProof: (proof: Promise<boolean>) => void },
            ) => {
                scratch = dirname(outputPath);
                await writeFile(outputPath, 'partial');
                options.onTerminationProof(exit.promise);
                const error = Object.assign(new Error('cancelled'), { code });
                markUnprovenNativeTermination(error, 'worker exit is unproven');
                throw error;
            },
        );

        try {
            await expect(decryptWorkingCopyWithWriter(sourcePath)).rejects.toThrow('cancelled');
            await expect(readFile(join(scratch, 'decrypted.pdf'), 'utf8')).resolves.toBe('partial');
            await expect(readFile(sourcePath, 'utf8')).resolves.toBe(sourceBytes);
        } finally {
            exit.resolve(true);
        }
        await vi.waitFor(async () => expect(await readdir(mocks.root)).toEqual(['working-copy.pdf']));
    });
});
