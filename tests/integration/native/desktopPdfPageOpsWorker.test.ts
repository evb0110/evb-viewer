import {wasmJobTelemetryRing} from '@wasm-runtime/wasmJobTelemetry';
import {once} from 'node:events';
import {copyFile, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir, totalmem} from 'node:os';
import {join} from 'node:path';
import {Worker} from 'node:worker_threads';
import {expect, it, vi} from 'vitest';
import {createMultiPagePdf} from '../pdfPageOpsWasmFixture';
import {WORKER_BUNDLES_BY_ID} from '@electron-worker-bundles/electronWorkerBundles.js';
import {probeDesktopPageOpsRasterCapabilities, runDesktopPageOpsWasm, shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {verifyPdfPageOpsRasterCapabilities} from '@electron/pdf/sourceDpiDetection';
import {loadPdfPageOpsWasmModule, readPdfPageOpsWasmIdentity} from '@node-runtime/pdfPageOpsWasmRunner';

const root = join(import.meta.dirname, '..', '..', '..');
const stagedPath = join(root, 'public/wasm/evb-pdf-page-ops.wasm');
const fixturePath = join(root, 'tests/fixtures/wasm/page-ops-missing-decoded.wasm');
const fixtureSha256 = '8a95bee5d1f15d4a73dba5959154fb8cee79d441b59332804f962ecf760507af';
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
        await expect(probeDesktopPageOpsRasterCapabilities(override, originalIdentity)).rejects.toMatchObject({
            code: 'wasm-integrity',
            message: expect.stringContaining('file identity changed'),
        });
    } finally {
        await rm(dir, {recursive: true, force: true});
    }
});

it('rejects a dispatcher missing the decoded-raster operation even with the same production exports', async () => {
    const staged = await loadPdfPageOpsWasmModule(stagedPath);
    const exportSignatures = (module: WebAssembly.Module) =>
        WebAssembly.Module.exports(module)
            .map(({name, kind}) => `${name}:${kind}`)
            .sort();
    const identity = await readPdfPageOpsWasmIdentity(fixturePath);
    await expect(probeDesktopPageOpsRasterCapabilities(fixturePath, identity)).rejects.toMatchObject({
        code: 'wasm-integrity',
        message: expect.stringContaining('SHA-256 mismatch'),
    });
    vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', {'page-ops': fixtureSha256});
    try {
        const fixture = await loadPdfPageOpsWasmModule(fixturePath);
        expect(exportSignatures(fixture)).toEqual(exportSignatures(staged));
        await expect(probeDesktopPageOpsRasterCapabilities(fixturePath, identity)).resolves.toBe(false);
    } finally {
        vi.unstubAllGlobals();
    }
});

it('reports live session capacity and retirement in real PageOps worker replies', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'evb-page-ops-worker-memory-'));
    let worker: Worker | undefined;
    try {
        const source = join(dir, 'source.pdf');
        await writeFile(source, 'fixture source for the session identity');
        const wasmModule = await WebAssembly.compile(await readFile(fixturePath));
        async function restart() {
            await worker?.terminate();
            worker = new Worker(join(root, 'dist-electron', WORKER_BUNDLES_BY_ID['pdf-page-ops'].fileName), {
                workerData: {wasmModule},
            });
        }

        const close = (sessionId: number) => ({kind: 'closeScanCleanupSession', sessionId});
        const highRamHost = totalmem() > 4096 * mib;
        const base = (highRamHost ? 256 : 128) * mib;
        const sample = (peakLinearBytes: number, retainedLinearBytes: number, retirementLimitBytes: number, retireWorker = false) => ({
            scope: 'page-ops',
            generation: 1,
            peakLinearBytes,
            retainedLinearBytes,
            retirementLimitBytes,
            retireWorker,
        });
        let id = 0;
        async function expectReply(request: object, expected: object) {
            if (worker === undefined) {
                throw new Error('The PageOps worker has not started');
            }
            const response = once(worker, 'message');
            worker.postMessage({id: ++id, request, host: {}});
            const [message] = await response;
            expect(message).toMatchObject({id, ...expected});
        }

        await restart();
        await expectReply(close(1), {ok: true, ...sample(small, small, base)});
        await expectReply(close(1), {ok: true, ...sample(small, small, base)});
        await expectReply(close(3), {ok: true, ...sample(large, large, base, true)});

        await restart();
        await expectReply(close(4), {
            ok: false, nativeErrorCode: 'panic', ...sample(large, 0, base, true),
            telemetry: {
                trapped: true,
                trap: {functionIndex: expect.any(Number), moduleOffset: expect.any(Number)},
                phases: {executeMs: expect.any(Number)},
            },
        });

        await restart();
        const sessionId = highRamHost ? 3 : 2;
        const retained = highRamHost ? large : 192 * mib;
        await expectReply({kind: 'inspectScanCleanupPdf', inputPath: source, sessionId, selector: {kind: 'pages', pages: [1]}}, {
            ok: true,
            ...sample(retained, retained, 2 * base),
        });
        await expectReply(close(1), {ok: true, ...sample(retained, retained, 2 * base)});
        await expectReply(close(sessionId), {ok: true, ...sample(retained, retained, base, true)});

        await restart();
        await expectReply(close(1), {ok: true, ...sample(small, small, base)});
    } finally {
        await worker?.terminate();
        await rm(dir, {recursive: true, force: true});
    }
});

it('records PageOps worker timing and read/write counts at the local owner', async () => {
    await shutdownPdfPageOpsWorkers();
    wasmJobTelemetryRing.clear();
    const dir = await mkdtemp(join(tmpdir(), 'evb-page-ops-telemetry-'));
    try {
        const input = join(dir, 'PW02b-private.pdf');
        const output = join(dir, 'subset.pdf');
        const pages = join(dir, 'pages.txt');
        await createMultiPagePdf(input, 2);
        await writeFile(pages, '2');
        const args = ['delete-pages', '--input', input, '--output', output, '--pages-file', pages];
        for (let run = 0; run < 2; run += 1) {
            const result = await runDesktopPageOpsWasm(stagedPath, args);
            expect(result.exitCode).toBe(0);
            expect(result).not.toHaveProperty('telemetry');
        }
        const [cold, warm] = wasmJobTelemetryRing.snapshot();
        expect(cold).toMatchObject({
            engine: 'page-ops', host: 'desktop', outcome: 'ok', trap: null,
            phases: {
                queueMs: expect.any(Number), downloadMs: null, compileReadyMs: expect.any(Number),
                instantiateMs: expect.any(Number), executeMs: expect.any(Number), releaseMs: expect.any(Number),
            },
        });
        expect(cold?.io?.hostReadCalls).toBeGreaterThan(0);
        expect(cold?.io?.hostWriteCalls).toBeGreaterThan(0);
        expect(cold?.io?.physicalWriteBytes).toBe((await readFile(output)).byteLength);
        expect(warm?.phases).toMatchObject({compileReadyMs: 0, instantiateMs: null});
        expect(JSON.stringify(wasmJobTelemetryRing.snapshot())).not.toContain('PW02b-private');
    } finally {
        await shutdownPdfPageOpsWorkers();
        await rm(dir, {recursive: true, force: true});
    }
});
