import { readFile } from 'node:fs/promises';
import { describe, expect, it, vi } from 'vitest';
import { admitNativeWasmTool } from '@contracts/admitNativeWasmTool';
import { WASM_REQUEST_ALLOCATION_ABI_VERSION } from '@contracts/getCheckedWasmMemoryView';
import { createNativeWasmThreadImports, createNativeWasmThreadMemory } from '@contracts/nativeWasmThreadHost';

const ABI = { prefix: 'evb_test', runExport: 'build' };
const ALLOCATION_VERSION_EXPORT = 'evb_wasm_request_allocation_abi_version';

function toolExports() {
    return {
        memory: new WebAssembly.Memory({ initial: 1 }),
        [ALLOCATION_VERSION_EXPORT]: () => WASM_REQUEST_ALLOCATION_ABI_VERSION,
        evb_test_alloc: (_byteLength: number) => 8,
        evb_test_free: (_pointer: number, _byteLength: number) => undefined,
        evb_test_build: (_pointer: number, _byteLength: number) => 0,
        evb_test_output_ptr: () => 8,
        evb_test_output_len: () => 1,
        evb_test_error_ptr: () => 0,
        evb_test_error_len: () => 0,
    };
}

describe('admitNativeWasmTool', () => {
    it('rejects a missing standard export', () => {
        const { evb_test_build: _build, ...exports } = toolExports();
        expect(admitNativeWasmTool(exports, ABI)).toEqual({ ok: false, reason: 'WASM export evb_test_build must be a function' });
    });

    it('requires the allocation ABI version', () => {
        const exports = { ...toolExports(), [ALLOCATION_VERSION_EXPORT]: () => 0 };
        expect(admitNativeWasmTool(exports, ABI)).toEqual({
            ok: false,
            reason: `WASM export ${ALLOCATION_VERSION_EXPORT} returned ABI version 0, expected ${WASM_REQUEST_ALLOCATION_ABI_VERSION}`,
        });
    });

    it('checks the version export arity before calling it', () => {
        const version = vi.fn((_unused: number) => WASM_REQUEST_ALLOCATION_ABI_VERSION);
        expect(admitNativeWasmTool({ ...toolExports(), [ALLOCATION_VERSION_EXPORT]: version }, ABI)).toEqual({
            ok: false,
            reason: `WASM export ${ALLOCATION_VERSION_EXPORT} has arity 1, expected 0`,
        });
        expect(version).not.toHaveBeenCalled();
    });

    it('rejects a tool whose allocation ABI probe traps', () => {
        const exports = {
            ...toolExports(),
            [ALLOCATION_VERSION_EXPORT]: () => {
                throw new WebAssembly.RuntimeError('unreachable');
            },
        };
        expect(admitNativeWasmTool(exports, ABI)).toEqual({
            ok: false,
            reason: `WASM export ${ALLOCATION_VERSION_EXPORT} failed to report its ABI version: RuntimeError: unreachable`,
        });
    });

    it('requires the declared host ABI version', () => {
        const exports = { ...toolExports(), evb_test_host_abi_version: () => 2 };
        expect(admitNativeWasmTool(exports, { ...ABI, abiVersion: { export: 'evb_test_host_abi_version', version: 3 } })).toEqual({
            ok: false,
            reason: 'WASM export evb_test_host_abi_version returned ABI version 2, expected 3',
        });
    });

    it('requires WebAssembly linear memory and the identity of any supplied memory', () => {
        const exports = toolExports();
        expect(admitNativeWasmTool({ ...exports, memory: () => 0 }, ABI)).toEqual({
            ok: false,
            reason: 'WASM export memory must be a WebAssembly.Memory',
        });
        expect(admitNativeWasmTool(exports, { ...ABI, expectedMemory: new WebAssembly.Memory({ initial: 1 }) })).toEqual({
            ok: false,
            reason: 'WASM export memory does not match the imported memory',
        });
    });

    it('rejects a compiled (f64) -> f64 export where the run export takes two parameters', () => {
        const module = new WebAssembly.Module(
            Uint8Array.of(
                0,
                97,
                115,
                109,
                1,
                0,
                0,
                0, // magic and version
                1,
                6,
                1,
                0x60,
                1,
                0x7c,
                1,
                0x7c, // (f64) -> f64
                3,
                2,
                1,
                0, // one function, of type 0
                7,
                5,
                1,
                1,
                0x66,
                0,
                0, // export function 0 as f
                10,
                6,
                1,
                4,
                0,
                0x20,
                0,
                0x0b, // return the first parameter
            ),
        );
        const { exports } = new WebAssembly.Instance(module);
        expect(admitNativeWasmTool({ ...toolExports(), evb_test_build: exports.f! }, ABI)).toEqual({
            ok: false,
            reason: 'WASM export evb_test_build has arity 1, expected 2',
        });
    });

    it('checks the arity of declared extra functions', () => {
        const exports = { ...toolExports(), evb_test_prepare: () => 0 };
        expect(admitNativeWasmTool(exports, { ...ABI, extraFunctions: { evb_test_prepare: 1 } })).toEqual({
            ok: false,
            reason: 'WASM export evb_test_prepare has arity 0, expected 1',
        });
    });

    it('admits the staged threaded document engine before initialization', async () => {
        const bytes = await readFile(new URL('../../../public/wasm/evb-engine-threads.wasm', import.meta.url));
        const memory = createNativeWasmThreadMemory();
        const spawnThread = vi.fn(() => -1);
        const { instance } = await WebAssembly.instantiate(bytes, {
            ...createNativeWasmThreadImports({ memory, spawnThread, writeOutput: () => undefined }),
            evb_host: {
                evb_host_source_len: vi.fn(),
                evb_host_source_read: vi.fn(),
                evb_host_open: vi.fn(),
                evb_host_write: vi.fn(),
                evb_host_move: vi.fn(),
                evb_host_progress: vi.fn(),
            },
        });

        const admitted = admitNativeWasmTool(instance.exports, {
            prefix: 'evb_engine',
            runExport: 'run',
            expectedMemory: memory,
            extraFunctions: { _initialize: 0, evb_engine_start_threads: 1, evb_engine_thread_fault_ptr: 0 },
        });
        expect(admitted.ok, admitted.ok ? undefined : admitted.reason).toBe(true);
        if (admitted.ok) {
            expect(admitted.tool.memory).toBe(memory);
        }
        expect(spawnThread).not.toHaveBeenCalled();
    });
});
