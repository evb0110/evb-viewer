import {once} from 'node:events';
import {copyFile, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir, totalmem} from 'node:os';
import {join} from 'node:path';
import {Worker} from 'node:worker_threads';
import {expect, it} from 'vitest';
import {WORKER_BUNDLES_BY_ID} from '@electron-worker-bundles/electronWorkerBundles.js';
import {probeDesktopPageOpsRasterCapabilities} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {verifyPdfPageOpsRasterCapabilities} from '@electron/pdf/sourceDpiDetection';
import {loadPdfPageOpsWasmModule, readPdfPageOpsWasmIdentity} from '@node-runtime/pdfPageOpsWasmRunner';

const root = join(import.meta.dirname, '..', '..', '..');
const stagedPath = join(root, 'public/wasm/evb-pdf-page-ops.wasm');
const fixturePath = join(root, 'tests/fixtures/wasm/page-ops-missing-decoded.wasm');
const mib = 1024 * 1024;
const small = 64 * 1024;
const large = 320 * mib;

it('qualifies a real PageOps override in the worker emitted by build:electron', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'evb-page-ops-override-'));
    try {
        const override = join(dir, 'override.wasm');
        await copyFile(stagedPath, override);
        await expect(verifyPdfPageOpsRasterCapabilities(override)).resolves.toBe(true);

        const originalIdentity = await readPdfPageOpsWasmIdentity(override);
        await copyFile(fixturePath, override);
        await expect(probeDesktopPageOpsRasterCapabilities(override, originalIdentity)).rejects.toThrow('was replaced after it was selected');
    } finally {
        await rm(dir, {recursive: true, force: true});
    }
});

it('rejects a dispatcher missing the decoded-raster operation even with the same production exports', async () => {
    const [staged, fixture] = await Promise.all([loadPdfPageOpsWasmModule(stagedPath), loadPdfPageOpsWasmModule(fixturePath)]);
    const exportSignatures = (module: WebAssembly.Module) =>
        WebAssembly.Module.exports(module)
            .map(({name, kind}) => `${name}:${kind}`)
            .sort();
    expect(exportSignatures(fixture)).toEqual(exportSignatures(staged));
    await expect(probeDesktopPageOpsRasterCapabilities(fixturePath, await readPdfPageOpsWasmIdentity(fixturePath))).resolves.toBe(false);
});

it('reports request peaks, retained capacity, and generations across growth, reuse, recycle, and errors', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'evb-page-ops-worker-memory-'));
    let worker: Worker | undefined;
    try {
        const source = join(dir, 'source.pdf');
        await writeFile(source, 'fixture source for the session identity');
        const wasmModule = await WebAssembly.compile(await readFile(fixturePath));
        worker = new Worker(join(root, 'dist-electron', WORKER_BUNDLES_BY_ID['pdf-page-ops'].fileName), {
            workerData: {wasmModule},
        });
        const runningWorker = worker;
        const inspect = 'inspect-scan-cleanup-pdf';
        const close = (id: number) => [inspect, '--close-session', String(id)];
        const sample = (generation: number, peakLinearBytes: number, retainedLinearBytes: number, linearMemoryBytes: number) => ({
            scope: 'page-ops',
            generation,
            peakLinearBytes,
            retainedLinearBytes,
            linearMemoryBytes,
        });
        let id = 0;
        async function expectReply(args: string[], expected: object) {
            const response = once(runningWorker, 'message');
            runningWorker.postMessage({id: ++id, args});
            const [message] = await response;
            expect(message).toMatchObject({id, ...expected});
        }

        await expectReply([], {ok: false, error: 'Missing command', ...sample(0, 0, 0, 0)});
        await expectReply(close(1), {ok: true, ...sample(1, small, small, small)});
        await expectReply(close(1), {ok: true, ...sample(1, small, small, small)});
        await expectReply(close(3), {ok: true, ...sample(1, large, 0, large)});
        await expectReply(close(1), {ok: true, ...sample(2, small, small, large)});
        await expectReply(close(4), {ok: false, nativeErrorCode: 'panic', ...sample(2, large, 0, large)});

        // Pick a capacity above this host tier's ordinary limit and below its
        // doubled limit for a worker with an open session.
        const highRamHost = totalmem() > 4096 * mib;
        const session = highRamHost ? 3 : 2;
        const retained = highRamHost ? large : 192 * mib;
        await expectReply([inspect, '--input', source, '--session-id', String(session)], {
            ok: true,
            ...sample(3, retained, retained, large),
        });
        await expectReply([], {ok: false, error: 'Missing command', ...sample(3, retained, retained, large)});
        await expectReply(close(session), {ok: true, ...sample(3, retained, 0, large)});
        await expectReply(close(1), {ok: true, ...sample(4, small, small, large)});
    } finally {
        await worker?.terminate();
        await rm(dir, {recursive: true, force: true});
    }
});
