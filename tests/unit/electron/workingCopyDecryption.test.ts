import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import fsPromises from 'node:fs/promises';
import { mkdtemp, readFile, readdir, rm, stat, writeFile } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { tmpdir } from 'node:os';
import { PDF_DECRYPT_OUTCOME_FORMAT, PDF_DECRYPT_OUTCOME_SCHEMA_VERSION } from '@contracts/pdfPageOpsWire.generated';

const mocks = vi.hoisted(() => ({
    run: vi.fn(),
    write: vi.fn<(path: unknown, data: unknown) => void>(),
    beforeOutputStat: undefined as (() => void) | undefined,
    root: '',
}));

vi.mock('electron', () => ({ app: { getPath: () => mocks.root } }));
vi.mock('@electron/engine', () => ({ runDesktopEngine: mocks.run }));
vi.mock('node:fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof import('node:fs/promises')>();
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
const rewritten = {
    format: PDF_DECRYPT_OUTCOME_FORMAT,
    schemaVersion: PDF_DECRYPT_OUTCOME_SCHEMA_VERSION,
    outcome: 'rewritten',
    wasEncrypted: true,
    revision: 6,
} as const;
const opened = {
    format: PDF_DECRYPT_OUTCOME_FORMAT,
    schemaVersion: PDF_DECRYPT_OUTCOME_SCHEMA_VERSION,
    outcome: 'opened',
    wasEncrypted: false,
    revision: null,
} as const;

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
        const posted = Promise.withResolvers<{ outputPath: string; payload?: unknown }>();
        const reply = Promise.withResolvers<{
            output: string | null;
            report: { pageCount: number; bytes: number; appended: boolean; data: unknown };
        }>();
        mocks.run.mockImplementation(
            async (job: { options: { payload?: unknown } }, _inputs: readonly string[], options?: { outputPath?: string }) => {
                posted.resolve({ outputPath: options!.outputPath!, payload: job.options.payload });
                return reply.promise;
            },
        );
        const canaryBytes = encodePdfPasswordBytes(canary);
        const request = decryptWorkingCopyWithWriter(sourcePath, canaryBytes);
        const { outputPath, payload } = await posted.promise;
        const scratch = dirname(outputPath);
        try {
            expect(payload).toBe(canary);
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
            reply.resolve({ output: outputPath, report: { pageCount: 1, bytes: plainBytes.length, appended: false, data: rewritten } });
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
        expect(canaryBytes.every((byte) => byte === 0)).toBe(true);
    });

    it.each([
        { password: undefined, expected: undefined },
        { password: '', expected: '' },
        { password: 'λ雪', expected: 'λ雪' },
        { password: 'a\0\r\nb\r', expected: 'a\0\r\nb\r' },
        { password: 'x'.repeat(4095), expected: 'x'.repeat(4095) },
    ])('preserves the exact password string (case %#) and leaves a plain source intact', async ({ password, expected }) => {
        await writeFile(sourcePath, plainBytes);
        const bytes = password === undefined ? undefined : encodePdfPasswordBytes(password);
        mocks.run.mockImplementation(async (job: { options: { operation: string; payload?: unknown } }) => {
            expect(job.options.operation).toBe('decryptFile');
            expect(job.options.payload).toBe(expected);
            return { output: null, report: { pageCount: 1, bytes: 0, appended: false, data: opened } };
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
        mocks.run.mockImplementation(async (_job: unknown, _inputs: readonly string[], options?: { outputPath?: string }) => {
            await writeFile(options!.outputPath!, plainBytes);
            return { output: options!.outputPath!, report: { pageCount: 1, bytes: plainBytes.length, appended: false, data: rewritten } };
        });
        mocks.beforeOutputStat = () => controller.abort(reason);

        await expect(decryptWorkingCopyWithWriter(sourcePath, undefined, controller.signal)).rejects.toBe(reason);
        await expect(readFile(sourcePath, 'utf8')).resolves.toBe(sourceBytes);
        await expect(readdir(mocks.root)).resolves.toEqual(['working-copy.pdf']);
    });
});
