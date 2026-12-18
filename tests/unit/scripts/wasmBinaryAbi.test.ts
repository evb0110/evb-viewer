import { describe, expect, it } from 'vitest';
import {
    assertWasmBinaryAbi,
    inspectWasmBinaryAbi,
    removeLinkedLibraryExports,
    type IFunctionSignature,
    type IWasmAbiSpec,
    type TValType,
} from '@scripts/lib/wasm-binary-abi.mjs';

const scalarCodes: Record<TValType, number> = {
    i32: 0x7f,
    i64: 0x7e,
    f32: 0x7d,
    f64: 0x7c,
    v128: 0x7b,
    funcref: 0x70,
    externref: 0x6f,
};

function u32(value: number) {
    const bytes: number[] = [];
    while (value >= 0x80) {
        bytes.push((value & 0x7f) | 0x80);
        value >>>= 7;
    }
    return [...bytes, value];
}

const header = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
const vector = (items: number[][]) => [...u32(items.length), ...items.flat()];
const sized = (bytes: number[]) => [...u32(bytes.length), ...bytes];
const section = (id: number, entries: number[][]) => [id, ...sized(vector(entries))];
const name = (value: string) => sized([...new TextEncoder().encode(value)]);
const values = (types: readonly TValType[]) => vector(types.map((type) => [scalarCodes[type]]));
const functionType = ({ params, results }: IFunctionSignature) => [0x60, ...values(params), ...values(results)];
const run: IFunctionSignature = { params: ['i32', 'i32'], results: ['i32'] };
const clock: IFunctionSignature = { params: ['i32', 'i64', 'i32'], results: ['i32'] };
const defined: IWasmAbiSpec['memory'] = { direction: 'defined', shared: false, memory64: false };
const threadedLimits = { hasMax: true, shared: true, memory64: false, initial: 32, max: 65_536 };

interface IFunctionImport {
    name: string;
    signature: IFunctionSignature;
}

interface IModuleOptions {
    imports?: IFunctionImport[];
    runType?: IFunctionSignature;
    runExport?: 'defined' | 'imported' | 'memory' | 'absent';
    extraFunction?: string;
    globals?: string[];
    memoryImported?: boolean;
    memoryShared?: boolean;
    memory64?: boolean;
    initial?: number;
    max?: number;
    invalidCode?: boolean;
}

function makeModule({
    imports = [],
    runType = run,
    runExport = 'defined',
    extraFunction,
    globals = [],
    memoryImported = false,
    memoryShared = false,
    memory64 = false,
    initial = 32,
    max,
    invalidCode = false,
}: IModuleOptions = {}) {
    const typeEntries = [functionType(runType), ...imports.map(({ signature }) => functionType(signature))];
    const importEntries = imports.map((entry, index) => [...name('env'), ...name(entry.name), 0, ...u32(index + 1)]);
    const flags = (max === undefined ? 0 : 1) | (memoryShared ? 2 : 0) | (memory64 ? 4 : 0);
    const limits = [flags, ...u32(initial), ...(max === undefined ? [] : u32(max))];
    if (memoryImported) {
        importEntries.push([...name('env'), ...name('memory'), 2, ...limits]);
    }
    const exportEntries = [[...name('memory'), 2, 0]];
    if (runExport !== 'absent') {
        exportEntries.push([...name('run'), runExport === 'memory' ? 2 : 0, ...u32(runExport === 'defined' ? imports.length : 0)]);
    }
    if (extraFunction !== undefined) {
        exportEntries.push([...name(extraFunction), 0, ...u32(imports.length)]);
    }
    exportEntries.push(...globals.map((global, index) => [...name(global), 3, ...u32(index)]));
    return Uint8Array.from([
        ...header,
        ...section(1, typeEntries),
        ...section(2, importEntries),
        ...section(3, [[0]]),
        ...(memoryImported ? [] : section(5, [limits])),
        ...section(
            6,
            globals.map(() => [0x7f, 0, 0x41, 0, 0x0b]),
        ), // immutable i32 globals
        ...section(7, exportEntries),
        ...section(10, [sized([0, invalidCode ? 0xff : 0x00, 0x0b])]), // unreachable satisfies any result type
    ]);
}

const spec: IWasmAbiSpec = {
    exports: { memory: { kind: 'memory' }, run: { kind: 'func', ...run } },
    imports: [],
    memory: defined,
};
const clockSpec: IWasmAbiSpec = { ...spec, imports: [{ module: 'env', name: 'clock', kind: 'func', ...clock }] };
const threadedSpec: IWasmAbiSpec = {
    ...spec,
    imports: [{ module: 'env', name: 'memory', kind: 'memory', limits: threadedLimits }],
    memory: { direction: 'imported', ...threadedLimits },
};
const threadedModule: IModuleOptions = { memoryImported: true, memoryShared: true, max: threadedLimits.max };

describe('compiled WASM ABI gate', () => {
    it('resolves imported and defined function indices and permits linker globals', () => {
        const bytes = makeModule({
            imports: [{ name: 'clock', signature: clock }],
            runExport: 'imported',
            extraFunction: 'defined',
            globals: ['__data_end', '__heap_base'],
        });
        expect(inspectWasmBinaryAbi(bytes).exports).toEqual([
            { name: 'memory', kind: 'memory', index: 0 },
            { name: 'run', kind: 'func', index: 0, ...clock },
            { name: 'defined', kind: 'func', index: 1, ...run },
            { name: '__data_end', kind: 'global', index: 0 },
            { name: '__heap_base', kind: 'global', index: 1 },
        ]);
        expect(() =>
            assertWasmBinaryAbi(
                bytes,
                {
                    ...clockSpec,
                    exports: { ...spec.exports, run: { kind: 'func', ...clock }, defined: { kind: 'func', ...run } },
                },
                'fixture.wasm',
            ),
        ).not.toThrow();
    });

    it('reads numeric, SIMD and reference value types in multi-value signatures', () => {
        const runType: IFunctionSignature = { params: ['i32', 'i64', 'f32', 'f64'], results: ['v128', 'funcref', 'externref'] };
        expect(inspectWasmBinaryAbi(makeModule({ runType })).exports[1]).toEqual({ name: 'run', kind: 'func', index: 0, ...runType });
    });

    it('accepts one defined memory without pinning its initial size', () => {
        for (const initial of [19, 56]) {
            expect(() => assertWasmBinaryAbi(makeModule({ initial }), spec, 'fixture.wasm')).not.toThrow();
        }
    });

    it('accepts a shared memory imported and re-exported with the exact limits', () => {
        expect(() => assertWasmBinaryAbi(makeModule(threadedModule), threadedSpec, 'fixture.wasm')).not.toThrow();
    });

    it.each([
        ['missing export', { runExport: 'absent' }, spec, 'export "run" kind expected func, got absent'],
        ['wrong kind', { runExport: 'memory' }, spec, 'export "run" kind expected func, got memory'],
        [
            'signature drift',
            { runType: { params: ['f64'], results: ['f64'] } },
            spec,
            'export "run" signature expected (i32, i32) -> i32, got (f64) -> f64',
        ],
        ['extra function', { extraFunction: 'extra' }, spec, 'export "extra" kind expected absent, got func'],
        ['non-global linker symbol', { extraFunction: '__heap_base' }, spec, 'export "__heap_base" kind expected global, got func'],
        ['unexpected global', { globals: ['internal'] }, spec, 'export "internal" kind expected absent, got global'],
        ['unnamed global', { globals: [''] }, spec, 'export "" kind expected absent, got global'],
        [
            'wide import parameter',
            { imports: [{ name: 'clock', signature: { ...clock, params: ['i32', 'i32', 'i32'] } }] },
            clockSpec,
            'import "env.clock" signature expected (i32, i64, i32) -> i32, got (i32, i32, i32) -> i32',
        ],
        [
            'duplicate import',
            {
                imports: [
                    { name: 'clock', signature: clock },
                    { name: 'clock', signature: clock },
                ],
            },
            clockSpec,
            'import "env.clock" count expected 1, got 2',
        ],
        ['extra import', { imports: [{ name: 'clock', signature: clock }] }, spec, 'import "env.clock" kind expected absent, got func'],
        ['missing import', {}, clockSpec, 'import "env.clock" kind expected func, got absent'],
        [
            'unshared imported memory',
            { ...threadedModule, memoryShared: false },
            threadedSpec,
            'import "env.memory".shared expected true, got false',
        ],
        ['lower imported memory maximum', { ...threadedModule, max: 256 }, threadedSpec, 'import "env.memory".max expected 65536, got 256'],
        ['defined shared memory', { memoryShared: true, max: 256 }, spec, 'memory.shared expected false, got true'],
        ['defined memory64', { memory64: true }, spec, 'memory.memory64 expected false, got true'],
    ] satisfies [string, IModuleOptions, IWasmAbiSpec, string][])('rejects %s', (_name, options, expected, error) => {
        const bytes = makeModule(options);
        expect(WebAssembly.validate(bytes)).toBe(true);
        expect(() => assertWasmBinaryAbi(bytes, expected, 'fixture.wasm')).toThrow(`fixture.wasm: ${error}`);
    });

    it('strips linked djvu_ and evb_pdf_tile_ function exports while keeping declared exports and linker globals', () => {
        const typeEntries = [functionType(run)];
        const exportEntries = [
            [...name('memory'), 2, 0],
            [...name('run'), 0, 0],
            [...name('djvu_decode_page'), 0, 0],
            [...name('evb_pdf_tile_render'), 0, 0],
            [...name('__heap_base'), 3, 0],
        ];
        const raw = Buffer.from([
            ...header,
            ...section(1, typeEntries),
            ...section(3, [[0]]),
            ...section(5, [[0, ...u32(1)]]),
            ...section(6, [[0x7f, 0, 0x41, 0, 0x0b]]),
            ...section(7, exportEntries),
            ...section(10, [sized([0, 0x00, 0x0b])]),
        ]);
        const stripped = removeLinkedLibraryExports(raw);
        expect(() => assertWasmBinaryAbi(stripped, spec, 'linked.wasm')).not.toThrow();
        expect(inspectWasmBinaryAbi(stripped).exports.map((entry) => entry.name)).toEqual(['memory', 'run', '__heap_base']);
    });

    it('rejects unsupported recursive types and truncated or invalid module bytes', () => {
        const recursive = Uint8Array.from([...header, 1, 5, 1, 0x4e, 1, 0x5f, 0]);
        expect(() => inspectWasmBinaryAbi(recursive)).toThrow('unsupported WASM type form 0x4e');
        expect(() => inspectWasmBinaryAbi(makeModule().slice(0, -1))).toThrow('truncated WASM bytes');
        expect(() => inspectWasmBinaryAbi(Uint8Array.from([1, ...header.slice(1)]))).toThrow('invalid WASM magic or version');
        expect(() => assertWasmBinaryAbi(makeModule({ invalidCode: true }), spec, 'fixture.wasm')).toThrow(
            'fixture.wasm: expected a valid supported WASM binary',
        );
    });
});
