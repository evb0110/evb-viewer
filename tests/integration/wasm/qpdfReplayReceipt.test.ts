import { execFile } from 'node:child_process';
import { access, mkdir, mkdtemp, readdir, readFile, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { promisify } from 'node:util';
import type { BrowserWindow } from 'electron';
import { build } from 'esbuild';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { installPageOpsQpdfTestLane } from '@tests/helpers/pageOpsQpdfTestLane';
import { buildQpdfRewriteReplayReceipt, QPDF_REWRITE_REPLAY_PINS } from '@contracts/diagnostics/replayReceipt';
import { runDesktopQpdfWasm, shutdownQpdfWasmWorkers } from '@electron/native-tools/qpdfWasmWorkerClient';
import { writeHostBugReportBundle } from '@electron/writeHostBugReportBundle';
import { replayQpdfReceipt, ReplayReceiptRejectedError } from '@node-runtime/qpdfReplayReceipt';
import { viewerBugReportFixture } from '@tests/helpers/diagnosticsPrivacyFixture';
import { createMultiPagePdf } from '../pdfPageOpsWasmFixture';
import { loadStagedWasmFixture, resolvePinnedWasmGlue } from '../stagedWasmFixture';

const app = vi.hoisted(() => ({ getPath: vi.fn(), getVersion: () => '1.2.3', isPackaged: false }));
vi.mock('electron', () => ({ app }));

const executeFile = promisify(execFile);
const wasmRelativePath = 'public/wasm/evb-qpdf.wasm';
const glueRelativePath = 'public/wasm/evb-qpdf.mjs';

function receiptFixture() {
    const receipt = buildQpdfRewriteReplayReceipt({
        wasmSha256: QPDF_REWRITE_REPLAY_PINS.wasm,
        glueSha256: QPDF_REWRITE_REPLAY_PINS.glue,
        mode: 'desktop-node-wasm',
        threads: 1,
    });
    if (receipt === null) {
        throw new Error('Expected a receipt for the registered pinned recipe');
    }
    return receipt;
}

describe('qpdf replay receipt', () => {
    let tempRoot: string;
    let scratchRoot: string;
    let uninstallPageOpsQpdfLane: (() => void) | null = null;

    beforeAll(() => {
        uninstallPageOpsQpdfLane = installPageOpsQpdfTestLane();
    });

    afterAll(async () => {
        await shutdownQpdfWasmWorkers();
        uninstallPageOpsQpdfLane?.();
        uninstallPageOpsQpdfLane = null;
    });

    beforeEach(async () => {
        tempRoot = await realpath(await mkdtemp(join(tmpdir(), 'evb-qpdf-receipt-')));
        scratchRoot = join(tempRoot, 'replay-scratch');
        await mkdir(scratchRoot);
    });

    afterEach(async () => {
        vi.restoreAllMocks();
        await rm(tempRoot, { recursive: true, force: true });
    });

    afterAll(shutdownQpdfWasmWorkers);

    it('round-trips a real writer receipt offline after qpdf refuses a rewrite and runs a valid control', async () => {
        const { path: wasmPath } = loadStagedWasmFixture(wasmRelativePath);
        const gluePath = resolvePinnedWasmGlue(glueRelativePath);
        const profile = join(tempRoot, 'profile');
        app.getPath.mockReturnValue(profile);
        const window = { isDestroyed: () => false } as BrowserWindow;
        const report = { reportJson: JSON.stringify(viewerBugReportFixture()) };
        const firstExport = await writeHostBugReportBundle(window, report);
        expect(firstExport).toMatchObject({ written: true, screenshotWritten: false });
        expect(await readdir(join(profile, 'bug-reports', firstExport.directoryName))).toEqual(['report.json']);

        const badInput = join(tempRoot, 'synthetic-original.pdf');
        const refusedOutput = join(tempRoot, 'refused.pdf');
        await writeFile(badInput, '%PDF-1.7\nsynthetic-refusal-proof\n');
        await expect(
            runDesktopQpdfWasm({ command: 'rewrite', inputPath: badInput, outputPath: refusedOutput }, { wasmPath }),
        ).rejects.toMatchObject({
            exitCode: 2,
        });
        await expect(access(refusedOutput)).rejects.toMatchObject({ code: 'ENOENT' });
        await rm(badInput);

        const exported = await writeHostBugReportBundle(window, report);
        expect(exported).toMatchObject({ written: true, screenshotWritten: false });
        const directory = join(profile, 'bug-reports', exported.directoryName);
        expect((await readdir(directory)).sort()).toEqual(['replay.v1.json', 'report.json']);
        const receiptPath = join(directory, 'replay.v1.json');
        expect(JSON.parse(await readFile(receiptPath, 'utf8'))).toEqual(receiptFixture());

        const controlRoot = join(tempRoot, 'control');
        await mkdir(controlRoot);
        await createMultiPagePdf(join(controlRoot, 'input.pdf'), 2);
        const runner = join(tempRoot, 'qpdf-replay-process.mjs');
        await build({
            entryPoints: [join(import.meta.dirname, 'qpdfReplayProcess.ts')],
            outfile: runner,
            platform: 'node',
            format: 'esm',
            bundle: true,
            tsconfig: 'tsconfig.base.json',
        });
        const { stdout } = await executeFile(
            process.execPath,
            [
                '--permission',
                `--allow-fs-read=${tempRoot}`,
                `--allow-fs-read=${wasmPath}`,
                `--allow-fs-read=${gluePath}`,
                `--allow-fs-write=${scratchRoot}`,
                runner,
                receiptPath,
                wasmPath,
                scratchRoot,
                controlRoot,
            ],
            { cwd: tempRoot, env: { NODE_OPTIONS: '' } },
        );
        expect(JSON.parse(stdout)).toEqual({
            outcome: { exitCode: 2, output: 'absent', scratch: 'clean', matched: true },
            scratchEntries: [],
            controlExitCode: 0,
            controlPageCount: 2,
        });
    });

    it.each([
        ['unknown version', { ...receiptFixture(), schemaVersion: 2 }],
        ['unknown operation', { ...receiptFixture(), operation: 'qpdf-inspect' }],
        ['unknown option', { ...receiptFixture(), options: { profile: 'arbitrary' } }],
        ['unknown fixture', { ...receiptFixture(), inputs: [{ slot: 'source', fixture: 'unknown' }] }],
        ['extra password', { ...receiptFixture(), options: { ...receiptFixture().options, password: 'secret' } }],
        ['extra path', { ...receiptFixture(), inputs: [{ ...receiptFixture().inputs[0], path: '/tmp/secret.pdf' }] }],
        ['extra traversal field', { ...receiptFixture(), outputPath: '../../outside.pdf' }],
        ['thread mismatch', { ...receiptFixture(), host: { ...receiptFixture().host, threads: 2 } }],
        ['oversized JSON', JSON.stringify(receiptFixture()).padEnd(4097, ' ')],
        ['malformed number', JSON.stringify(receiptFixture()).replace('"threads":1', '"threads":1e400')],
        ['non-finite number', { ...receiptFixture(), host: { ...receiptFixture().host, threads: Number.NaN } }],
    ])('rejects %s before dispatch', async (_name, receipt) => {
        const compile = vi.spyOn(WebAssembly, 'compile');
        const outcome = replayQpdfReceipt(receipt, { wasmPath: join(tempRoot, 'missing.wasm'), scratchRoot });
        await expect(outcome).rejects.toBeInstanceOf(ReplayReceiptRejectedError);
        await expect(outcome).rejects.toMatchObject({ reason: 'invalid-receipt' });
        expect(compile).not.toHaveBeenCalled();
        expect(await readdir(scratchRoot)).toEqual([]);
    });

    it.each(['wasm', 'glue'] as const)('rejects a %s digest mismatch before dispatch', async (artifact) => {
        const { path: wasmPath } = loadStagedWasmFixture(wasmRelativePath);
        const receipt = receiptFixture();
        receipt.artifacts[artifact][0].sha256 = '0'.repeat(64);
        const compile = vi.spyOn(WebAssembly, 'compile');
        const outcome = replayQpdfReceipt(JSON.stringify(receipt), { wasmPath, scratchRoot });
        await expect(outcome).rejects.toBeInstanceOf(ReplayReceiptRejectedError);
        await expect(outcome).rejects.toMatchObject({ reason: 'artifact-mismatch' });
        expect(compile).not.toHaveBeenCalled();
        expect(await readdir(scratchRoot)).toEqual([]);
    });
});
