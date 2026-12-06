import {describe, expect, it, vi} from 'vitest';
import {WASM_REQUEST_ALLOCATION_ABI_VERSION} from '@contracts/getCheckedWasmMemoryView';
import {callNativeWasmTool, callNativeWasmToolWithRecovery, readNativeWasmTool, type INativeWasmTool} from '@wasm-runtime/nativeWasmTool';

const wasmPageBytes = 65_536;
const requestPointer = 16;
const outputPointer = 32;
const limits = {label: 'test tool', maxRequestBytes: 3, maxOutputBytes: 3};
const abi = {prefix: 'test', runExport: 'execute'};

function createTool(shared = false) {
    const memory = new WebAssembly.Memory({initial: 1, maximum: 2, shared});
    return {
        memory,
        alloc: vi.fn<INativeWasmTool['alloc']>((_byteLength) => requestPointer),
        free: vi.fn<INativeWasmTool['free']>((_pointer, _byteLength) => undefined),
        run: vi.fn<INativeWasmTool['run']>((_pointer, _byteLength) => 0),
        outputPtr: vi.fn(() => outputPointer),
        outputLen: vi.fn(() => 1),
        errorPtr: vi.fn(() => outputPointer),
        errorLen: vi.fn(() => 0),
    } satisfies INativeWasmTool;
}

function createExports(tool = createTool()): WebAssembly.Exports {
    return {
        memory: tool.memory,
        evb_wasm_request_allocation_abi_version: () => WASM_REQUEST_ALLOCATION_ABI_VERSION,
        test_alloc: tool.alloc,
        test_free: tool.free,
        test_execute: tool.run,
        test_output_ptr: tool.outputPtr,
        test_output_len: tool.outputLen,
        test_error_ptr: tool.errorPtr,
        test_error_len: tool.errorLen,
    };
}

function createRecovery(runError = new Error('Desktop run failed')) {
    return {
        onAllocationFailure: vi.fn(),
        onRunError: vi.fn((_error: unknown): never => {
            throw runError;
        }),
        onFreeError: vi.fn(),
    };
}

describe('readNativeWasmTool', () => {
    it('rejects exports with the wrong allocation ABI version', () => {
        expect(
            readNativeWasmTool(
                {
                    ...createExports(),
                    evb_wasm_request_allocation_abi_version: () => WASM_REQUEST_ALLOCATION_ABI_VERSION + 1,
                },
                abi,
            ),
        ).toBeNull();
    });
});

describe('native WASM byte calls', () => {
    it.each([0, limits.maxRequestBytes + 1])('rejects a %i-byte request before allocation', (size) => {
        const tool = createTool();
        const recovery = createRecovery();
        expect(callNativeWasmToolWithRecovery(tool, limits, new Uint8Array(size), recovery)).toEqual({
            status: 'failed',
            error: {code: 'too-large', message: 'test tool request exceeds the admission ceiling'},
        });
        expect(tool.alloc).not.toHaveBeenCalled();
        expect(recovery.onAllocationFailure).not.toHaveBeenCalled();
    });

    it('recovers a zero allocation before run or free, but lets a thrown allocator error propagate', () => {
        const tool = createTool();
        const recovery = createRecovery();
        const request = Uint8Array.of(1);
        const allocationError = new WebAssembly.RuntimeError('allocator trapped');
        tool.alloc.mockReturnValueOnce(0).mockImplementationOnce(() => {
            throw allocationError;
        });

        expect(callNativeWasmToolWithRecovery(tool, limits, request, recovery)).toEqual({
            status: 'failed',
            error: {code: 'too-large', message: 'test tool could not allocate request memory'},
        });
        expect(() => callNativeWasmToolWithRecovery(tool, limits, request, recovery)).toThrow(allocationError);
        expect(recovery.onAllocationFailure).toHaveBeenCalledOnce();
        expect(recovery.onRunError).not.toHaveBeenCalled();
        expect(tool.run).not.toHaveBeenCalled();
        expect(tool.free).not.toHaveBeenCalled();
    });

    it.each([false, true])('copies the exact request and fresh output after memory grows (shared=%s)', (shared) => {
        const tool = createTool(shared);
        expect(tool.memory.buffer).toBeInstanceOf(shared ? SharedArrayBuffer : ArrayBuffer);
        const request = Uint8Array.of(99, 1, 2, 3, 99).subarray(1, 4);
        const grownOutputPointer = wasmPageBytes + outputPointer;
        tool.run.mockImplementation((pointer, length) => {
            expect(pointer).toBe(requestPointer);
            expect(length).toBe(limits.maxRequestBytes);
            expect(new Uint8Array(tool.memory.buffer, pointer - 1, length + 2)).toEqual(Uint8Array.of(0, 1, 2, 3, 0));
            tool.memory.grow(1);
            new Uint8Array(tool.memory.buffer, grownOutputPointer - 1, 5).set([99, 4, 5, 6, 99]);
            return 0;
        });
        tool.outputPtr.mockReturnValue(grownOutputPointer);
        tool.outputLen.mockReturnValue(limits.maxOutputBytes);

        const result = callNativeWasmTool(tool, limits, request);
        expect(result.status).toBe('succeeded');
        if (result.status !== 'succeeded') {
            throw new Error(result.error.message);
        }
        expect(result.output.buffer).toBeInstanceOf(ArrayBuffer);
        expect(result.output.buffer).not.toBe(tool.memory.buffer);
        expect(result.output.byteOffset).toBe(0);
        expect(result.output.buffer.byteLength).toBe(limits.maxOutputBytes);
        new Uint8Array(tool.memory.buffer, grownOutputPointer, 3).fill(0);
        expect(result.output).toEqual(Uint8Array.of(4, 5, 6));
        expect(tool.free).toHaveBeenCalledExactlyOnceWith(requestPointer, request.length);
    });

    it.each([
        {length: 0, code: 'invalid-request'},
        {length: limits.maxOutputBytes + 1, code: 'too-large'},
    ])('rejects a $length-byte output before reading its pointer', ({length, code}) => {
        const tool = createTool();
        tool.outputLen.mockReturnValue(length);
        expect(callNativeWasmTool(tool, limits, Uint8Array.of(1))).toEqual({
            status: 'failed',
            error: {code, message: 'test tool returned an invalid output envelope'},
        });
        expect(tool.outputPtr).not.toHaveBeenCalled();
        expect(tool.free).toHaveBeenCalledExactlyOnceWith(requestPointer, 1);
    });

    it.each([
        {name: 'output', resultCode: 0},
        {name: 'error', resultCode: -1},
    ])('checks the $name span after a returned run and still frees the request', ({resultCode}) => {
        const tool = createTool();
        const recovery = createRecovery();
        tool.outputPtr.mockReturnValue(wasmPageBytes - 1);
        tool.outputLen.mockReturnValue(2);
        tool.errorPtr.mockReturnValue(wasmPageBytes - 1);
        tool.errorLen.mockReturnValue(2);
        tool.run.mockReturnValue(resultCode);

        expect(() => callNativeWasmToolWithRecovery(tool, limits, Uint8Array.of(1), recovery)).toThrow(
            new RangeError('test tool returned a memory span outside linear memory'),
        );
        expect(tool.free).toHaveBeenCalledExactlyOnceWith(requestPointer, 1);
        expect(recovery.onRunError).not.toHaveBeenCalled();
    });

    it.each([
        {
            name: 'native error envelope',
            source: '{"code":"invalid-request","message":"invalid input"}',
            code: 'invalid-request',
            message: 'invalid input',
        },
        {name: 'plain error text', source: 'invalid input', code: 'native-failure', message: 'invalid input'},
    ])('decodes $name from a checked copy of shared error bytes', ({source, code, message}) => {
        const tool = createTool(true);
        const encoded = new TextEncoder().encode(source);
        new Uint8Array(tool.memory.buffer, outputPointer, encoded.length).set(encoded);
        tool.run.mockReturnValue(-1);
        tool.errorLen.mockReturnValue(encoded.length);

        expect(callNativeWasmTool(tool, limits, Uint8Array.of(1))).toEqual({
            status: 'failed',
            error: {code, message},
        });
    });
});
