import {cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import path from 'node:path';
import {describe, expect, it} from 'vitest';
import {checkStagedWasmImportContracts} from '@scripts/check-wasm-import-contracts.mjs';
import {assertWasmImportContract, parseWasmImports} from '@scripts/lib/wasmImportContracts.mjs';
import {TESSERACT_ENGINE_REVISION} from '@scripts/wasm-artifacts.mjs';

const wasmHeader = [0, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
const i32 = 0x7f;
const i64 = 0x7e;
const f32 = 0x7d;
const f64 = 0x7c;
const env = (name: string) => [3, ...Buffer.from('env'), Buffer.byteLength(name), ...Buffer.from(name)];

// The fixture sections each fit in a one-byte u32 LEB128 length.
function importOnlyModule(types: number[][], imports: number[][]) {
    const typeSection = [types.length, ...types.flat()];
    const importSection = [imports.length, ...imports.flat()];
    return Uint8Array.of(...wasmHeader, 1, typeSection.length, ...typeSection, 2, importSection.length, ...importSection);
}

function scanCleanupModule(param = i32, result = f64, extraImports: number[][] = []) {
    return importOnlyModule(
        [
            [0x60, 0, 1, result],
            [0x60, 3, param, i32, i32, 0],
        ],
        [[...env('evb_progress'), 0, 1], [...env('evb_now_ms'), 0, 0], ...extraImports],
    );
}

describe('WebAssembly binary imports', () => {
    it('resolves multi-value functions, table elements and limits, and global mutability', () => {
        const wasm = importOnlyModule(
            [[0x60, 2, i64, f32, 2, i32, f64]],
            [
                [...env('run'), 0, 0],
                [...env('table'), 1, 0x70, 1, 2, 5],
                [...env('refs'), 1, 0x6f, 0, 0],
                [...env('offset'), 3, i64, 1],
                [...env('scale'), 3, f32, 0],
            ],
        );
        expect(WebAssembly.validate(wasm)).toBe(true);
        expect(parseWasmImports(wasm)).toEqual([
            {module: 'env', name: 'run', kind: 'function', signature: {params: ['i64', 'f32'], results: ['i32', 'f64']}},
            {module: 'env', name: 'table', kind: 'table', signature: {element: 'funcref', min: 2, max: 5}},
            {module: 'env', name: 'refs', kind: 'table', signature: {element: 'externref', min: 0, max: null}},
            {module: 'env', name: 'offset', kind: 'global', signature: {type: 'i64', mutable: true}},
            {module: 'env', name: 'scale', kind: 'global', signature: {type: 'f32', mutable: false}},
        ]);
    });

    it('rejects a u32 length that overflows in its fifth LEB128 byte', () => {
        const wasm = Uint8Array.of(...wasmHeader, 2, 0x80, 0x80, 0x80, 0x80, 0x10);
        expect(() => parseWasmImports(wasm)).toThrow('Invalid WebAssembly u32 LEB128');
    });

    it('fails when an import would read past the end of its section', () => {
        const wasm = Uint8Array.of(...wasmHeader, 2, 2, 1, 3, 0, 3, 0, 0, 0);
        expect(() => parseWasmImports(wasm)).toThrow('Truncated WebAssembly data');
    });
});

describe('exact WASM import allowlists', () => {
    const scanEngine = 'evb-scan-cleanup.wasm';
    const threadsEngine = 'evb-scan-cleanup-threads.wasm';

    it('accepts reordered imports and type indices', () => {
        const wasm = scanCleanupModule();
        expect(WebAssembly.validate(wasm)).toBe(true);
        expect(() => assertWasmImportContract(scanEngine, wasm)).not.toThrow();
    });

    it.each([
        ['unexpected', 'evb_unexpected'],
        ['duplicate', 'evb_progress'],
    ])('rejects an %s added import', (_, name) => {
        const wasm = scanCleanupModule(i32, f64, [[...env(name), 0, 1]]);
        expect(WebAssembly.validate(wasm)).toBe(true);
        expect(() => assertWasmImportContract(scanEngine, wasm)).toThrow(`unexpected import "env"."${name}"`);
    });

    it.each([
        ['parameter', i64, f64, 'evb_progress'],
        ['result', i32, f32, 'evb_now_ms'],
    ])('rejects a changed function %s type with the same name', (_, param, result, name) => {
        const wasm = scanCleanupModule(param, result);
        expect(WebAssembly.validate(wasm)).toBe(true);
        expect(() => assertWasmImportContract(scanEngine, wasm)).toThrow(`changed import "env"."${name}": expected function`);
    });

    it('rejects a removed import', () => {
        const wasm = importOnlyModule([[0x60, 0, 1, f64]], [[...env('evb_now_ms'), 0, 0]]);
        expect(() => assertWasmImportContract(scanEngine, wasm)).toThrow('missing import "env"."evb_progress"');
    });

    it.each([
        ['maximum', [3, 32, 0xff, 0xff, 3], '{"min":32,"max":65535,"shared":true}'],
        ['shared flag', [1, 32, 0x80, 0x80, 4], '{"min":32,"max":65536,"shared":false}'],
    ])('rejects a changed memory %s', (_, replacement, signature) => {
        const wasm = readFileSync(new URL(`../../../public/wasm/${threadsEngine}`, import.meta.url));
        const memoryImport = Buffer.from([...env('memory'), 2, 3, 32, 0x80, 0x80, 4]);
        const offset = wasm.indexOf(memoryImport);
        expect(offset).toBeGreaterThanOrEqual(0);
        expect(wasm.lastIndexOf(memoryImport)).toBe(offset);
        wasm.set(replacement, offset + memoryImport.length - replacement.length);
        expect(WebAssembly.validate(wasm)).toBe(true);
        expect(() => assertWasmImportContract(threadsEngine, wasm)).toThrow(
            `changed import "env"."memory": expected memory {"min":32,"max":65536,"shared":true}, found memory ${signature}`,
        );
    });

    it('checks all ten staged engines, the revisioned Tesseract alias, and the desktop host copy', () => {
        expect(checkStagedWasmImportContracts()).toBe(12);
    });

    it.each([
        ['missing', 'evb-qpdf.mjs'],
        ['modified', `evb-tesseract-${TESSERACT_ENGINE_REVISION}.mjs`],
    ])('rejects %s Emscripten glue in the staged pairs', (change, name) => {
        const root = mkdtempSync(path.join(tmpdir(), 'evb-wasm-contract-'));
        try {
            for (const directory of ['public', 'resources']) {
                mkdirSync(path.join(root, directory));
                cpSync(new URL(`../../../${directory}/wasm/`, import.meta.url), path.join(root, directory, 'wasm'), {recursive: true});
            }
            const gluePath = path.join(root, 'public/wasm', name);
            if (change === 'missing') {
                rmSync(gluePath);
                expect(() => checkStagedWasmImportContracts(root)).toThrow(`Cannot read staged WASM asset public/wasm/${name}`);
            } else {
                const bytes = readFileSync(gluePath);
                bytes.writeUInt8(bytes.readUInt8(0) ^ 1, 0);
                writeFileSync(gluePath, bytes);
                expect(() => checkStagedWasmImportContracts(root)).toThrow(
                    `public/wasm/${name} does not match its pinned size and SHA-256`,
                );
            }
        } finally {
            rmSync(root, {force: true, recursive: true});
        }
    });
});
