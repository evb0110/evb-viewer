import { readdir, readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { QPDF_REWRITE_REPLAY_PINS } from '@contracts/diagnostics/replayReceipt';
import { replayQpdfReceipt } from '@node-runtime/qpdfReplayReceipt';
import {
    executeDesktopQpdfCommand,
    loadQpdfModuleFactory,
    loadQpdfWasmModule,
    resolveDesktopQpdfMjsPath,
} from '@node-runtime/qpdfWasmRunner';

const [receiptPath, wasmPath, scratchRoot, controlRoot] = process.argv.slice(2);
if (!receiptPath || !wasmPath || !scratchRoot || !controlRoot || process.permission?.has('net') !== false) {
    throw new Error('Expected the replay paths and a network-denied Node process');
}

const outcome = await replayQpdfReceipt(await readFile(receiptPath, 'utf8'), { wasmPath, scratchRoot });
const scratchEntries = await readdir(scratchRoot);
const [wasmModule, factory] = await Promise.all([
    loadQpdfWasmModule(wasmPath, QPDF_REWRITE_REPLAY_PINS.wasm),
    loadQpdfModuleFactory(resolveDesktopQpdfMjsPath(wasmPath)),
]);
const control = await executeDesktopQpdfCommand(wasmModule, factory, {
    command: 'page-count',
    inputPath: join(controlRoot, 'input.pdf'),
});

process.stdout.write(
    JSON.stringify({ outcome, scratchEntries, controlExitCode: control.exitCode, controlPageCount: Number(control.stdout) }),
);
