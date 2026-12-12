import { resolve } from 'node:path';
import { assertPdfPageOpsRasterCapabilities } from '@node-runtime/pdfPageOpsRasterCapabilities';
import { createPdfPageOpsWasmRunner } from '@node-runtime/pdfPageOpsWasmRunner';
import { loadVerifiedWasmModule } from '@node-runtime/verifiedWasmLoader';

/**
 * Qualifies one staged `evb-pdf-page-ops.wasm` for Scan Cleanup raster
 * detection. Prints `{"sha256":"…"}` for the exact bytes that passed the
 * witnesses; any failure exits nonzero with the path and witness error.
 *
 * Usage: node --import tsx scripts/qualifyPdfPageOpsRaster.ts <staged-wasm-path> <expected-sha256>
 */
async function main() {
    const args = process.argv.slice(2);
    if (args.length !== 2 || !args[0] || !args[1]) {
        throw new Error('Usage: qualifyPdfPageOpsRaster.ts <staged-wasm-path> <expected-sha256>');
    }
    const wasmPath = resolve(args[0]);
    try {
        const { module, sha256 } = await loadVerifiedWasmModule({ role: 'page-ops', filePath: wasmPath, expectedSha256: args[1] });
        const runner = createPdfPageOpsWasmRunner(module);
        try {
            await assertPdfPageOpsRasterCapabilities(runner);
        } finally {
            runner.dispose();
        }
        process.stdout.write(`${JSON.stringify({ sha256 })}\n`);
    } catch (error) {
        throw new Error(`${wasmPath} failed PageOps raster qualification`, { cause: error });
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
