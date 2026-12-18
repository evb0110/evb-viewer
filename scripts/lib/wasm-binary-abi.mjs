/** @typedef {'i32' | 'i64' | 'f32' | 'f64' | 'v128' | 'funcref' | 'externref'} TValType */
/** @typedef {{params: readonly TValType[], results: readonly TValType[]}} IFunctionSignature */
/** @typedef {{kind: 'func'} & IFunctionSignature} IFunction */
/** @typedef {{hasMax: boolean, shared: boolean, memory64: boolean, initial: number | bigint, max?: number | bigint}} IMemoryLimits */
/** @typedef {{direction: 'defined' | 'imported'} & IMemoryLimits} IMemory */
/** @typedef {Pick<IMemory, 'direction' | 'shared' | 'memory64'> & Partial<IMemoryLimits>} IMemorySpec */
/** @typedef {{module: string, name: string} & (IFunction | {kind: 'memory', limits: IMemoryLimits} | {kind: 'table' | 'global' | 'tag'})} IWasmImport */
/** @typedef {{name: string, index: number} & (IFunction | {kind: 'memory' | 'table' | 'global' | 'tag'})} IWasmExport */
/** @typedef {{exports: Record<string, IFunction | {kind: 'memory'}>, imports: readonly IWasmImport[], memory: IMemorySpec}} IWasmAbiSpec */

const WASM_HEADER = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
const decoder = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });
/** @type {Record<number, TValType>} */
const VALUE_TYPES = {
    0x7f: 'i32',
    0x7e: 'i64',
    0x7d: 'f32',
    0x7c: 'f64',
    0x7b: 'v128',
    0x70: 'funcref',
    0x6f: 'externref',
};
/** @type {readonly IWasmExport['kind'][]} */
const EXTERNAL_KINDS = ['func', 'table', 'memory', 'global', 'tag'];
const LINKER_GLOBALS = new Set(['__data_end', '__heap_base']);

class BinaryReader {
    offset = 0;

    /** @param {Uint8Array<ArrayBuffer>} bytes */
    constructor(bytes) {
        this.bytes = bytes;
    }

    get done() {
        return this.offset === this.bytes.byteLength;
    }

    byte() {
        const value = this.bytes[this.offset];
        if (value === undefined) {
            throw new Error('truncated WASM bytes');
        }
        this.offset++;
        return value;
    }

    /** @param {number} length */
    take(length) {
        const end = this.offset + length;
        if (end > this.bytes.byteLength) {
            throw new Error('truncated WASM bytes');
        }
        const bytes = this.bytes.subarray(this.offset, end);
        this.offset = end;
        return bytes;
    }

    /** @param {32 | 64} width */
    unsignedLeb(width) {
        let value = 0n;
        for (let shift = 0; shift < width; shift += 7) {
            const byte = this.byte();
            const chunk = byte & 0x7f;
            const remaining = width - shift;
            if (remaining < 7 && chunk >= 2 ** remaining) {
                break;
            }
            value |= BigInt(chunk) << BigInt(shift);
            if ((byte & 0x80) === 0) {
                return value;
            }
        }
        throw new Error(`invalid unsigned WASM LEB128 (u${width})`);
    }

    u32() {
        return Number(this.unsignedLeb(32));
    }

    /** @template T @param {() => T} readEntry @returns {T[]} */
    vector(readEntry) {
        const count = this.u32();
        const entries = [];
        for (let index = 0; index < count; index++) {
            entries.push(readEntry());
        }
        return entries;
    }

    name() {
        return decoder.decode(this.take(this.u32()));
    }

    valueType() {
        const code = this.byte();
        const type = VALUE_TYPES[code];
        if (!type) {
            throw new Error(`unsupported WASM value type 0x${code.toString(16)}`);
        }
        return type;
    }

    functionType() {
        const form = this.byte();
        if (form !== 0x60) {
            throw new Error(`unsupported WASM type form 0x${form.toString(16)}, expected a function type (0x60)`);
        }
        return {
            params: this.vector(() => this.valueType()),
            results: this.vector(() => this.valueType()),
        };
    }

    externalKind() {
        const code = this.byte();
        const kind = EXTERNAL_KINDS[code];
        if (!kind) {
            throw new Error(`unsupported WASM external kind ${code}`);
        }
        return kind;
    }

    /** @returns {IMemoryLimits} */
    memoryLimits() {
        const flags = this.u32();
        if (flags > 0x07) {
            throw new Error(`unsupported WASM memory limits flags 0x${flags.toString(16)}`);
        }
        const hasMax = Boolean(flags & 0x01);
        const shared = Boolean(flags & 0x02);
        const memory64 = Boolean(flags & 0x04);
        const readPages = () => (memory64 ? this.unsignedLeb(64) : this.u32());
        return {
            hasMax,
            shared,
            memory64,
            initial: readPages(),
            ...(hasMax ? { max: readPages() } : {}),
        };
    }
}

/** @param {IFunctionSignature[]} types @param {number} index @returns {IFunction} */
function resolveFunctionType(types, index) {
    const type = types[index];
    if (!type) {
        throw new Error(`WASM function references missing type index ${index}`);
    }
    return { kind: 'func', ...type };
}

/** @param {BinaryReader} section @param {IFunctionSignature[]} types @returns {IWasmImport} */
function readImport(section, types) {
    const module = section.name();
    const name = section.name();
    const kind = section.externalKind();
    switch (kind) {
        case 'func':
            return { module, name, ...resolveFunctionType(types, section.u32()) };
        case 'memory':
            return { module, name, kind, limits: section.memoryLimits() };
        case 'table': {
            section.valueType();
            const flags = section.u32();
            if (flags > 1) {
                throw new Error(`unsupported WASM table limits flags 0x${flags.toString(16)}`);
            }
            section.u32(); // minimum
            if (flags === 1) {
                section.u32(); // maximum
            }
            break;
        }
        case 'global':
            section.valueType();
            section.byte(); // mutability
            break;
        case 'tag':
            section.byte(); // attribute
            section.u32(); // type index
            break;
    }
    return { module, name, kind };
}

/**
 * Reads the binary ABI and compiles the module to validate sections and
 * instructions outside that ABI.
 * @param {Uint8Array<ArrayBuffer>} wasmBytes
 */
export function inspectWasmBinaryAbi(wasmBytes) {
    const reader = new BinaryReader(wasmBytes);
    if (!reader.take(WASM_HEADER.length).every((byte, index) => byte === WASM_HEADER[index])) {
        throw new Error('invalid WASM magic or version, expected a version 1 module');
    }

    /** @type {IFunctionSignature[]} */
    let types = [];
    /** @type {IWasmImport[]} */
    let imports = [];
    /** @type {IFunction[]} */
    const functions = [];
    /** @type {IMemory[]} */
    const memories = [];
    /** @type {IWasmExport[]} */
    let exports = [];
    while (!reader.done) {
        const id = reader.byte();
        const bytes = reader.take(reader.u32());
        const section = new BinaryReader(bytes);
        switch (id) {
            case 1:
                types = section.vector(() => section.functionType());
                break;
            case 2:
                imports = section.vector(() => readImport(section, types));
                for (const entry of imports) {
                    if (entry.kind === 'func') {
                        functions.push(entry);
                    } else if (entry.kind === 'memory') {
                        memories.push({ direction: 'imported', ...entry.limits });
                    }
                }
                break;
            case 3:
                for (const typeIndex of section.vector(() => section.u32())) {
                    functions.push(resolveFunctionType(types, typeIndex));
                }
                break;
            case 5:
                for (const limits of section.vector(() => section.memoryLimits())) {
                    memories.push({ direction: 'defined', ...limits });
                }
                break;
            case 7:
                exports = section.vector(() => {
                    const name = section.name();
                    const kind = section.externalKind();
                    const index = section.u32();
                    if (kind === 'func') {
                        const signature = functions[index];
                        if (!signature) {
                            throw new Error(`WASM export "${name}" references missing function index ${index}`);
                        }
                        // An exported imported function carries the same signature.
                        return { name, index, kind, params: signature.params, results: signature.results };
                    }
                    return { name, index, kind };
                });
                break;
            default:
                continue;
        }
        if (!section.done) {
            throw new Error(`unexpected trailing bytes in WASM section ${id}`);
        }
    }
    new WebAssembly.Module(wasmBytes);
    return { exports, imports, memories };
}

/** @param {IFunctionSignature} signature */
function formatSignature({ params, results }) {
    const result = results.length === 1 ? results[0] : `(${results.join(', ')})`;
    return `(${params.join(', ')}) -> ${result}`;
}

/**
 * @param {Uint8Array<ArrayBuffer>} wasmBytes
 * @param {IWasmAbiSpec} spec
 * @param {string} label
 */
export function assertWasmBinaryAbi(wasmBytes, spec, label) {
    let actual;
    try {
        actual = inspectWasmBinaryAbi(wasmBytes);
    } catch (error) {
        throw new Error(`${label}: expected a valid supported WASM binary, got ${error instanceof Error ? error.message : String(error)}`, {
            cause: error,
        });
    }

    /** @param {string} subject @param {unknown} expected @param {unknown} observed @returns {never} */
    function mismatch(subject, expected, observed) {
        throw new Error(`${label}: ${subject} expected ${String(expected ?? 'absent')}, got ${String(observed ?? 'absent')}`);
    }

    /** @param {string} subject @param {IFunctionSignature} expected @param {IFunctionSignature} observed */
    function assertSignature(subject, expected, observed) {
        const expectedSignature = formatSignature(expected);
        const actualSignature = formatSignature(observed);
        if (expectedSignature !== actualSignature) {
            mismatch(`${subject} signature`, expectedSignature, actualSignature);
        }
    }

    /**
     * @param {string} subject
     * @param {Partial<IMemory>} expected
     * @param {IMemoryLimits & Partial<Pick<IMemory, 'direction'>>} observed
     */
    function assertMemory(subject, expected, observed) {
        for (const key of /** @type {const} */ (['direction', 'shared', 'memory64', 'initial', 'max', 'hasMax'])) {
            const observedValue = observed[key];
            if (expected[key] !== undefined && expected[key] !== observedValue) {
                mismatch(`${subject}.${key}`, expected[key], observedValue);
            }
        }
    }

    const unmatchedImports = [...actual.imports];
    for (const expected of spec.imports) {
        const subject = `import "${expected.module}.${expected.name}"`;
        const matches = unmatchedImports.filter(({ module, name }) => module === expected.module && name === expected.name);
        if (matches.length > 1) {
            mismatch(`${subject} count`, 1, matches.length);
        }
        const entry = matches[0];
        if (!entry || entry.kind !== expected.kind) {
            mismatch(`${subject} kind`, expected.kind, entry?.kind);
        }
        if (expected.kind === 'func' && entry.kind === 'func') {
            assertSignature(subject, expected, entry);
        } else if (expected.kind === 'memory' && entry.kind === 'memory') {
            assertMemory(subject, expected.limits, entry.limits);
        }
        unmatchedImports.splice(unmatchedImports.indexOf(entry), 1);
    }
    const unexpectedImport = unmatchedImports[0];
    if (unexpectedImport) {
        mismatch(`import "${unexpectedImport.module}.${unexpectedImport.name}" kind`, undefined, unexpectedImport.kind);
    }

    const exports = new Map(actual.exports.map((entry) => [entry.name, entry]));
    for (const [name, expected] of Object.entries(spec.exports)) {
        const subject = `export "${name}"`;
        const entry = exports.get(name);
        if (!entry || entry.kind !== expected.kind) {
            mismatch(`${subject} kind`, expected.kind, entry?.kind);
        }
        if (expected.kind === 'func' && entry.kind === 'func') {
            assertSignature(subject, expected, entry);
        }
        exports.delete(name);
    }
    for (const { name, kind } of exports.values()) {
        if (LINKER_GLOBALS.has(name)) {
            if (kind !== 'global') {
                mismatch(`export "${name}" kind`, 'global', kind);
            }
        } else {
            mismatch(`export "${name}" kind`, undefined, kind);
        }
    }

    const memory = actual.memories[0];
    if (!memory || actual.memories.length !== 1) {
        mismatch('memory count', 1, actual.memories.length);
    }
    assertMemory('memory', spec.memory, memory);
}

/**
 * djvu-rs and pdf-tile export their own entry points when linked as libraries.
 * Remove only those function exports before validating our worker ABI.
 * @param {Buffer<ArrayBuffer>} bytes
 */
export function removeLinkedLibraryExports(bytes) {
    /** @param {number} n */
    function leb(n) {
        const encoded = [];
        while (n >= 128) {
            encoded.push((n & 127) | 128);
            n >>>= 7;
        }
        return Buffer.from([...encoded, n]);
    }
    const module = new BinaryReader(bytes);
    module.take(WASM_HEADER.length);
    while (!module.done) {
        const start = module.offset;
        const id = module.byte();
        const section = new BinaryReader(module.take(module.u32()));
        if (id !== 7) {
            continue;
        }
        const entries = section
            .vector(() => {
                const offset = section.offset;
                const name = section.name();
                const kind = section.externalKind();
                section.u32();
                return kind === 'func' && (name.startsWith('djvu_') || name.startsWith('evb_pdf_tile_'))
                    ? null
                    : section.bytes.subarray(offset, section.offset);
            })
            .filter((entry) => entry !== null);
        const body = Buffer.concat([leb(entries.length), ...entries]);
        return Buffer.concat([bytes.subarray(0, start + 1), leb(body.length), body, bytes.subarray(module.offset)]);
    }
    return bytes;
}
