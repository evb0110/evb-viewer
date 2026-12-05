import {createHash} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {assertPdfPageOpsRasterCapabilities} from '@node-runtime/pdfPageOpsRasterCapabilities';
import {createPdfPageOpsWasmRunner} from '@node-runtime/pdfPageOpsWasmRunner';

/**
 * Qualifies one staged `evb-pdf-page-ops.wasm` for Scan Cleanup raster
 * detection. Prints `{"sha256":"…"}` for the exact bytes that passed the
 * witnesses; any failure exits nonzero with the path and witness error.
 *
 * Usage: node --import tsx scripts/qualifyPdfPageOpsRaster.ts <staged-wasm-path>
 */
async function main() {
    const args = process.argv.slice(2);
    if (args.length !== 1 || !args[0]) {
        throw new Error('Usage: qualifyPdfPageOpsRaster.ts <staged-wasm-path>');
    }
    const wasmPath = resolve(args[0]);
    try {
        const bytes = await readFile(wasmPath);
        const sha256 = createHash('sha256').update(bytes).digest('hex');
        const runner = createPdfPageOpsWasmRunner(await WebAssembly.compile(bytes));
        try {
            await assertPdfPageOpsRasterCapabilities(runner);
        } finally {
            runner.dispose();
        }
        process.stdout.write(`${JSON.stringify({sha256})}\n`);
    } catch (error) {
        throw new Error(`${wasmPath} failed PageOps raster qualification`, {cause: error});
    }
}

function describeError(error: unknown): string {
    if (!(error instanceof Error)) {
        return String(error);
    }
    return error.cause === undefined ? error.message : `${error.message}: ${describeError(error.cause)}`;
}

main().catch((error: unknown) => {
    process.stderr.write(`${describeError(error)}\n`);
    process.exit(1);
});
