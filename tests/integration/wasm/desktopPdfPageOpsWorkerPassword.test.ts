import type { EventEmitter } from 'node:events';
import { existsSync } from 'node:fs';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import type { TDesktopPageOpsReply, TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import { FILE_REQUEST_HEADER } from '@contracts/browserPageOpsWasm.generated';
import type * as TRunner from '@node-runtime/pdfPageOpsWasmRunner';
import { installPageOpsQpdfTestLane } from '../../helpers/pageOpsQpdfTestLane';
import { createMultiPagePdf, runQpdf } from '../pdfPageOpsWasmFixture';

const probe = vi.hoisted(() => ({
    beforeGuest: vi.fn<(frame: Uint8Array, wipeInput: boolean | undefined) => void>(),
    beforeReply: vi.fn<(reply: TDesktopPageOpsReply<'decrypt'>) => void>(),
    port: null as EventEmitter | null,
}));

vi.mock('node:worker_threads', async (importOriginal) => {
    const actual = await importOriginal<typeof import('node:worker_threads')>();
    const { loadStagedWasmFixture: loadFixture } = await import('../stagedWasmFixture');
    const { EventEmitter: Port } = await import('node:events');
    probe.port = new Port();
    return {
        ...actual,
        parentPort: Object.assign(probe.port, { postMessage: probe.beforeReply }),
        workerData: { wasmModule: loadFixture('public/wasm/evb-pdf-page-ops.wasm').module },
    };
});

vi.mock('@node-runtime/pdfPageOpsWasmRunner', async (importOriginal) => {
    const actual = await importOriginal<typeof TRunner>();
    return {
        ...actual,
        createPdfPageOpsWasmRunner(module: WebAssembly.Module) {
            const runner = actual.createPdfPageOpsWasmRunner(module);
            return {
                ...runner,
                runFileRequest(frame: Uint8Array, io: TRunner.IHostIoContext, options?: { wipeInput?: boolean }) {
                    probe.beforeGuest(frame, options?.wipeInput);
                    return runner.runFileRequest(frame, io, options);
                },
            };
        },
    };
});

describe('PageOps worker password ownership', () => {
    let root: string;
    let plainPath: string;
    let encryptedPath: string;
    let uninstallTestLane: (() => void) | null = null;

    beforeAll(async () => {
        uninstallTestLane = installPageOpsQpdfTestLane();
        root = await mkdtemp(join(tmpdir(), 'page-ops-worker-password-'));
        plainPath = join(root, 'plain.pdf');
        encryptedPath = join(root, 'encrypted.pdf');
        await createMultiPagePdf(plainPath, 1);
        await runQpdf({
            command: 'fixture-encrypt',
            inputPath: plainPath,
            outputPath: encryptedPath,
            userPassword: 'correct',
            ownerPassword: 'owner',
            revision: 6,
        });
        await import('@electron/native-tools/pdfPageOpsWorker');
    });

    afterAll(async () => {
        probe.port?.removeAllListeners();
        const { shutdownQpdfWasmWorkers } = await import('@electron/native-tools/qpdfWasmWorkerClient');
        await shutdownQpdfWasmWorkers();
        uninstallTestLane?.();
        uninstallTestLane = null;
        await rm(root, { force: true, recursive: true });
    });

    it.each([
        { password: undefined, encrypted: false },
        { password: [], encrypted: false },
        { password: [0xc3, 0xa9, 0, 13, 10, 13], encrypted: false },
        { password: Array<number>(4095).fill(120), encrypted: false },
        { password: [110, 111], encrypted: true },
    ])(
        'preserves the password frame, unlinks the private carrier file, and wipes the in-memory copy (case %#)',
        async ({ password, encrypted }) => {
            probe.beforeGuest.mockReset();
            probe.beforeReply.mockReset();
            const request: TDesktopPageOpsRequest<'decrypt'> = {
                kind: 'decrypt',
                inputPath: encrypted ? encryptedPath : plainPath,
                outputPath: join(root, 'decrypted.pdf'),
            };
            let passwordFilePath: string | undefined;
            let host: Record<string, unknown> = {};
            if (password !== undefined) {
                if (password.length === 0) {
                    host = { passwordEmpty: true };
                } else {
                    passwordFilePath = join(root, `pw-${Math.random().toString(36).slice(2)}.bin`);
                    await writeFile(passwordFilePath, Uint8Array.from(password), { mode: 0o600 });
                    host = { passwordFilePath, passwordByteLength: password.length };
                }
            }
            let receivedFrame: Uint8Array | undefined;
            let receivedTail: number[] | undefined;
            probe.beforeGuest.mockImplementation((frame) => {
                receivedFrame = frame;
                receivedTail = Array.from(frame.subarray(FILE_REQUEST_HEADER.bytes));
                if (passwordFilePath) {
                    expect(existsSync(passwordFilePath)).toBe(false);
                }
            });
            probe.port!.emit('message', { id: 23, request, host });
            expect(probe.beforeGuest).toHaveBeenCalledExactlyOnceWith(expect.any(Uint8Array), true);
            expect(receivedTail).toEqual(password ?? []);
            expect(receivedFrame).toEqual(new Uint8Array(receivedFrame!.length));
            if (passwordFilePath) {
                expect(existsSync(passwordFilePath)).toBe(false);
            }
            expect(probe.beforeReply).toHaveBeenCalledOnce();
            expect(probe.beforeReply.mock.calls[0]?.[0]).toMatchObject(
                encrypted
                    ? { id: 23, kind: 'decrypt', ok: false, nativeErrorCode: 'needs-password' }
                    : { id: 23, kind: 'decrypt', ok: true, data: expect.objectContaining({ outcome: 'opened' }) },
            );
        },
    );
});
