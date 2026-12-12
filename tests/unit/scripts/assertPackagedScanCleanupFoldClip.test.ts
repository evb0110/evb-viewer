import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, it } from 'vitest';

it('starts the fold-clip smoke worker with only a compiled module and the WASM digest', async () => {
    const root = await mkdtemp(join(tmpdir(), 'evb-fold-clip-worker-'));
    try {
        const wasm = Buffer.from('0061736d01000000', 'hex');
        const digest = createHash('sha256').update(wasm).digest('hex');
        const wasmPath = join(root, 'empty.wasm');
        const workerPath = join(root, 'fold-clip-worker.mjs');
        await writeFile(wasmPath, wasm);
        await writeFile(
            workerPath,
            `import assert from 'node:assert/strict';
import {parentPort, workerData} from 'node:worker_threads';

assert.deepEqual(Object.keys(workerData).sort(), ['module', 'moduleSha256']);
assert.ok(workerData.module instanceof WebAssembly.Module);
assert.equal(workerData.moduleSha256, ${JSON.stringify(digest)});

parentPort.on('message', ({callId}) => {
    parentPort.postMessage({
        type: 'call-result',
        callId,
        ok: true,
        result: {outputs: [
            {metadataJson: JSON.stringify({foldClipRightPx: 37})},
            {metadataJson: JSON.stringify({foldClipLeftPx: 37})},
        ]},
    });
});
parentPort.postMessage({type: 'ready', moduleSha256: workerData.moduleSha256});
`,
        );

        const run = spawnSync(process.execPath, ['scripts/release/assert-packaged-scan-cleanup-fold-clip.mjs', workerPath, wasmPath], {
            encoding: 'utf8',
            timeout: 3_000,
        });

        expect(run.error).toBeUndefined();
        expect(run.status, run.stderr).toBe(0);
    } finally {
        await rm(root, { recursive: true, force: true });
    }
});
