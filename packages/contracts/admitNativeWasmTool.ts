import { WASM_REQUEST_ALLOCATION_ABI_VERSION } from '@contracts/getCheckedWasmMemoryView';

/** The bounded request and result ABI shared by first-party native WASM tools. */
export interface INativeWasmStandardExports {
    memory: WebAssembly.Memory;
    alloc(byteLength: number): number;
    free(pointer: number, byteLength: number): void;
    run(pointer: number, byteLength: number): number;
    outputPtr(): number;
    outputLen(): number;
    errorPtr(): number;
    errorLen(): number;
}

export interface INativeWasmToolAbi {
    prefix: string;
    runExport: string;
    /** Identifies the host import ABI the module was built for. */
    abiVersion?: { export: string; version: number };
}

type TWasmFunction = (...args: number[]) => number;

type TAdmission<TExtra> =
    { ok: true; tool: INativeWasmStandardExports; extra: { [Name in keyof TExtra]: TWasmFunction } } | { ok: false; reason: string };

function readFunction(exports: WebAssembly.Exports, name: string, arity: number): TWasmFunction | string {
    const value = exports[name];
    if (typeof value !== 'function') {
        return `WASM export ${name} must be a function`;
    }
    if (value.length !== arity) {
        return `WASM export ${name} has arity ${value.length}, expected ${arity}`;
    }
    return value as TWasmFunction;
}

function checkAbiVersion(exports: WebAssembly.Exports, name: string, expected: number): string | null {
    const readVersion = readFunction(exports, name, 0);
    if (typeof readVersion === 'string') {
        return readVersion;
    }
    try {
        const version = readVersion();
        return version === expected ? null : `WASM export ${name} returned ABI version ${String(version)}, expected ${expected}`;
    } catch (error) {
        return `WASM export ${name} failed to report its ABI version: ${String(error)}`;
    }
}

/** Admit one instance before invoking its startup or request exports. */
export function admitNativeWasmTool<TExtra extends Record<string, number> = Record<never, never>>(
    exports: WebAssembly.Exports,
    {
        prefix,
        runExport,
        abiVersion,
        expectedMemory,
        extraFunctions,
    }: INativeWasmToolAbi & {
        expectedMemory?: WebAssembly.Memory;
        extraFunctions?: TExtra;
    },
): TAdmission<TExtra> {
    const { memory } = exports;
    if (!(memory instanceof WebAssembly.Memory)) {
        return { ok: false, reason: 'WASM export memory must be a WebAssembly.Memory' };
    }
    if (expectedMemory !== undefined && memory !== expectedMemory) {
        return { ok: false, reason: 'WASM export memory does not match the imported memory' };
    }

    const allocationError = checkAbiVersion(exports, 'evb_wasm_request_allocation_abi_version', WASM_REQUEST_ALLOCATION_ABI_VERSION);
    if (allocationError !== null) {
        return { ok: false, reason: allocationError };
    }
    if (abiVersion !== undefined) {
        const hostError = checkAbiVersion(exports, abiVersion.export, abiVersion.version);
        if (hostError !== null) {
            return { ok: false, reason: hostError };
        }
    }

    const standard = {
        alloc: [`${prefix}_alloc`, 1],
        free: [`${prefix}_free`, 2],
        run: [`${prefix}_${runExport}`, 2],
        outputPtr: [`${prefix}_output_ptr`, 0],
        outputLen: [`${prefix}_output_len`, 0],
        errorPtr: [`${prefix}_error_ptr`, 0],
        errorLen: [`${prefix}_error_len`, 0],
    } as const satisfies Record<keyof Omit<INativeWasmStandardExports, 'memory'>, readonly [string, number]>;
    const tool = { memory } as INativeWasmStandardExports;
    for (const [key, [name, arity]] of Object.entries(standard)) {
        const fn = readFunction(exports, name, arity);
        if (typeof fn === 'string') {
            return { ok: false, reason: fn };
        }
        tool[key as keyof typeof standard] = fn;
    }

    const extra: Array<[string, TWasmFunction]> = [];
    for (const [name, arity] of Object.entries(extraFunctions ?? {})) {
        const fn = readFunction(exports, name, arity);
        if (typeof fn === 'string') {
            return { ok: false, reason: fn };
        }
        extra.push([name, fn]);
    }
    return { ok: true, tool, extra: Object.fromEntries(extra) as { [Name in keyof TExtra]: TWasmFunction } };
}
