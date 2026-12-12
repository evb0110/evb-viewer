import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { WASM_REQUEST_ALLOCATION_ABI_VERSION } from '@contracts/getCheckedWasmMemoryView';
import { createPdfSearchWasmRunner, PdfSearchNativeError } from '@electron/features/search/pdfSearchWasmRunner';
import { PDF_SEARCH_WASM_EXPORT_PREFIX } from '@contracts/searchIndexWire';
import {
    callNativeWasmTool,
    callNativeWasmToolWithRecovery,
    callNativeWasmToolWithWriter,
    NATIVE_WASM_ENGINE_FAULT,
    readNativeWasmTool,
    type INativeWasmTool,
} from '@wasm-runtime/nativeWasmTool';

const wasmPageBytes = 65_536;
const requestPointer = 16;
const outputPointer = 32;
const limits = { label: 'test tool', maxRequestBytes: 3, maxOutputBytes: 3 };
const abi = { prefix: 'test', runExport: 'execute' };

function createTool(shared = false) {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 2, shared });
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

function createExports(tool = createTool(), { prefix, runExport } = abi): WebAssembly.Exports {
    return {
        memory: tool.memory,
        evb_wasm_request_allocation_abi_version: () => WASM_REQUEST_ALLOCATION_ABI_VERSION,
        [`${prefix}_alloc`]: tool.alloc,
        [`${prefix}_free`]: tool.free,
        [`${prefix}_${runExport}`]: tool.run,
        [`${prefix}_output_ptr`]: tool.outputPtr,
        [`${prefix}_output_len`]: tool.outputLen,
        [`${prefix}_error_ptr`]: tool.errorPtr,
        [`${prefix}_error_len`]: tool.errorLen,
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

function desktopRunnerWithTwoInstances(first: ReturnType<typeof createTool>) {
    const second = createTool();
    new Uint8Array(first.memory.buffer)[outputPointer] = 41;
    new Uint8Array(second.memory.buffer)[outputPointer] = 42;
    const searchAbi = { prefix: PDF_SEARCH_WASM_EXPORT_PREFIX, runExport: 'run' };
    const instanceFor = (tool: ReturnType<typeof createTool>) => ({
        exports: createExports(tool, searchAbi),
    });
    const instantiate = vi
        .spyOn(WebAssembly, 'Instance')
        .mockImplementationOnce(function () {
            return instanceFor(first);
        })
        .mockImplementationOnce(function () {
            return instanceFor(second);
        });
    onTestFinished(() => void instantiate.mockRestore());
    const module = new WebAssembly.Module(Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0));
    return createPdfSearchWasmRunner(module);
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
    it('reports a Desktop run trap as a panic, skips guest free and serves the next call on a fresh instance', () => {
        const tool = createTool();
        tool.run.mockImplementation(() => {
            throw new WebAssembly.RuntimeError('search run trapped');
        });
        const runner = desktopRunnerWithTwoInstances(tool);
        const request = Uint8Array.of(1);

        expect(() => runner.run(request)).toThrow(
            expect.objectContaining({
                name: PdfSearchNativeError.name,
                code: 'panic',
                message: 'search run trapped',
            }),
        );
        expect(tool.free).not.toHaveBeenCalled();
        expect(runner.run(request)).toEqual(Uint8Array.of(42));
    });

    it('keeps Desktop output when guest free traps and serves the next call on a fresh instance', () => {
        const tool = createTool();
        tool.free.mockImplementation(() => {
            throw new WebAssembly.RuntimeError('search free trapped');
        });
        const runner = desktopRunnerWithTwoInstances(tool);
        const request = Uint8Array.of(1);

        expect(runner.run(request)).toEqual(Uint8Array.of(41));
        expect(runner.run(request)).toEqual(Uint8Array.of(42));
        expect(tool.free).toHaveBeenCalledExactlyOnceWith(requestPointer, 1);
    });

    it.each([0, limits.maxRequestBytes + 1])('rejects a %i-byte request before allocation', (size) => {
        const tool = createTool();
        const recovery = createRecovery();
        expect(callNativeWasmToolWithRecovery(tool, limits, new Uint8Array(size), recovery)).toEqual({
            status: 'failed',
            error: { code: 'too-large', message: 'test tool request exceeds the admission ceiling' },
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
            error: { code: 'too-large', message: 'test tool could not allocate request memory' },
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
        { length: 0, code: 'invalid-request' },
        { length: limits.maxOutputBytes + 1, code: 'too-large' },
    ])('rejects a $length-byte output before reading its pointer', ({ length, code }) => {
        const tool = createTool();
        tool.outputLen.mockReturnValue(length);
        expect(callNativeWasmTool(tool, limits, Uint8Array.of(1))).toEqual({
            status: 'failed',
            error: { code, message: 'test tool returned an invalid output envelope' },
        });
        expect(tool.outputPtr).not.toHaveBeenCalled();
        expect(tool.free).toHaveBeenCalledExactlyOnceWith(requestPointer, 1);
    });

    it.each([
        { name: 'output', resultCode: 0 },
        { name: 'error', resultCode: -1 },
    ])('checks the $name span after a returned run and still frees the request', ({ resultCode }) => {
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
        { name: 'plain error text', source: 'invalid input', code: 'native-failure', message: 'invalid input' },
    ])('decodes $name from a checked copy of shared error bytes', ({ source, code, message }) => {
        const tool = createTool(true);
        const encoded = new TextEncoder().encode(source);
        new Uint8Array(tool.memory.buffer, outputPointer, encoded.length).set(encoded);
        tool.run.mockReturnValue(-1);
        tool.errorLen.mockReturnValue(encoded.length);

        expect(callNativeWasmTool(tool, limits, Uint8Array.of(1))).toEqual({
            status: 'failed',
            error: { code, message },
        });
    });

    it.each([false, true])('writes directly into WASM linear memory via callNativeWasmToolWithWriter (shared=%s)', (shared) => {
        const tool = createTool(shared);
        const grownOutputPointer = wasmPageBytes + outputPointer;
        const writeInto = vi.fn((target: Uint8Array) => {
            expect(target.buffer).toBe(tool.memory.buffer);
            expect(target.byteOffset).toBe(requestPointer);
            expect(target.byteLength).toBe(3);
            target.set([7, 8, 9]);
        });
        tool.run.mockImplementation((pointer, length) => {
            expect(pointer).toBe(requestPointer);
            expect(length).toBe(3);
            expect(new Uint8Array(tool.memory.buffer, pointer - 1, length + 2)).toEqual(Uint8Array.of(0, 7, 8, 9, 0));
            tool.memory.grow(1);
            new Uint8Array(tool.memory.buffer, grownOutputPointer, 3).set([10, 11, 12]);
            return 0;
        });
        tool.outputPtr.mockReturnValue(grownOutputPointer);
        tool.outputLen.mockReturnValue(3);

        const result = callNativeWasmToolWithWriter(tool, limits, 3, writeInto);
        expect(result).toEqual({ status: 'succeeded', output: Uint8Array.of(10, 11, 12) });
        expect(writeInto).toHaveBeenCalledOnce();
        expect(tool.free).toHaveBeenCalledExactlyOnceWith(requestPointer, 3);
    });

    it.each([0, -1, Number.NaN, limits.maxRequestBytes + 1])(
        'rejects invalid byteLength %s in callNativeWasmToolWithWriter before alloc or writeInto',
        (byteLength) => {
            const tool = createTool();
            const writeInto = vi.fn();
            expect(callNativeWasmToolWithWriter(tool, limits, byteLength, writeInto)).toEqual({
                status: 'failed',
                error: { code: 'too-large', message: 'test tool request exceeds the admission ceiling' },
            });
            expect(tool.alloc).not.toHaveBeenCalled();
            expect(writeInto).not.toHaveBeenCalled();
            expect(tool.run).not.toHaveBeenCalled();
            expect(tool.free).not.toHaveBeenCalled();
        },
    );

    it('frees the allocation when writeInto throws, and skips free on WASM trap or engine fault', () => {
        const writeErrorTool = createTool();
        const writeFailure = new RangeError('writer mismatch');
        expect(() =>
            callNativeWasmToolWithWriter(writeErrorTool, limits, 2, () => {
                throw writeFailure;
            }),
        ).toThrow(writeFailure);
        expect(writeErrorTool.run).not.toHaveBeenCalled();
        expect(writeErrorTool.free).toHaveBeenCalledExactlyOnceWith(requestPointer, 2);

        const trapTool = createTool();
        const trap = new WebAssembly.RuntimeError('run trapped');
        trapTool.run.mockImplementation(() => {
            throw trap;
        });
        expect(() => callNativeWasmToolWithWriter(trapTool, limits, 2, (target) => target.set([1, 2]))).toThrow(trap);
        expect(trapTool.free).not.toHaveBeenCalled();

        const faultTool = createTool();
        faultTool.run.mockReturnValue(NATIVE_WASM_ENGINE_FAULT);
        expect(callNativeWasmToolWithWriter(faultTool, limits, 2, (target) => target.set([1, 2]))).toEqual({
            status: 'failed',
            error: { code: 'panic', message: 'test tool stopped: one of its threads failed' },
        });
        expect(faultTool.free).not.toHaveBeenCalled();
    });
});
