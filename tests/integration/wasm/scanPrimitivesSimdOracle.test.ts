import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {beforeAll, describe, expect, it} from 'vitest';

const projectRoot = resolve(import.meta.dirname, '../../..');
const oracleRelativePath = '.tmp/wasm-tests/scan-primitives-simd-oracle.wasm';
const oraclePath = resolve(projectRoot, oracleRelativePath);

type TOracleExportName = 'evb_scan_simd_distance' | 'evb_scan_simd_morphology' | 'evb_scan_simd_background';

const requiredExports: readonly TOracleExportName[] = ['evb_scan_simd_distance', 'evb_scan_simd_morphology', 'evb_scan_simd_background'];

let compiledModule: WebAssembly.Module;
let instanceExports: WebAssembly.Exports;

function decodeOracleStatus(status: number): {caseId: number; index: number} {
    const unsigned = status >>> 0;
    return {
        caseId: unsigned >>> 16,
        index: (unsigned & 0xffff) - 1,
    };
}

function runOracleExport(kernel: string, exportName: TOracleExportName): void {
    const entry = instanceExports[exportName];
    expect(typeof entry, `Missing WASM export ${exportName} in ${oracleRelativePath}`).toBe('function');
    const status = (entry as () => number)();
    if (status !== 0) {
        const {caseId, index} = decodeOracleStatus(status);
        expect.fail(
            `${kernel} (${exportName}) wasm32+simd128 mismatch at case ${caseId}, index ${index} (status=0x${(status >>> 0).toString(16)})`,
        );
    }
    expect(status).toBe(0);
}

describe('scan-primitives wasm32+simd128 exact oracle', () => {
    beforeAll(() => {
        let bytes: Buffer<ArrayBuffer>;
        try {
            bytes = readFileSync(oraclePath);
        } catch (cause) {
            throw new Error(
                `Missing staged scan-primitives SIMD oracle at ${oraclePath}. Run \`node scripts/build-scan-primitives-simd-oracle.mjs\` from the repository root.`,
                {cause},
            );
        }
        compiledModule = new WebAssembly.Module(bytes);
        const imports = WebAssembly.Module.imports(compiledModule);
        expect(imports, `${oracleRelativePath} must have zero module imports`).toEqual([]);
        const exportsByName = new Map(WebAssembly.Module.exports(compiledModule).map((entry) => [entry.name, entry.kind]));
        for (const name of requiredExports) {
            expect(exportsByName.get(name), `Expected function export ${name} in ${oracleRelativePath}`).toBe('function');
        }
        instanceExports = new WebAssembly.Instance(compiledModule, {}).exports;
    });

    it('declares zero imports and exports all three SIMD oracle entry points', () => {
        expect(WebAssembly.Module.imports(compiledModule)).toEqual([]);
        for (const name of requiredExports) {
            expect(typeof instanceExports[name]).toBe('function');
        }
    });

    it('verifies distance wasm32+simd128 vertical passes against the exact full-plane reference', () => {
        runOracleExport('distance', 'evb_scan_simd_distance');
    });

    it('verifies grayscale morphology wasm32+simd128 passes against the exact window reference', () => {
        runOracleExport('morphology', 'evb_scan_simd_morphology');
    });

    it('verifies background surface normalization and f64 accumulation wasm32+simd128 kernels against scalar references', () => {
        runOracleExport('background', 'evb_scan_simd_background');
    });
});
