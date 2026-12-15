import { isDeepStrictEqual } from 'node:util';

/** @typedef {{params: string[], results: string[]}} IFunctionSignature */
/** @typedef {{min: number, max: number | null}} ILimits */
/** @typedef {{module: string, name: string}} IImportName */
/**
 * @typedef {IImportName & (
 *   {kind: 'function', signature: IFunctionSignature} |
 *   {kind: 'memory', signature: ILimits & {shared: boolean}} |
 *   {kind: 'table', signature: ILimits & {element: string}} |
 *   {kind: 'global', signature: {type: string, mutable: boolean}}
 * )} IWasmImport
 */

const WASM_HEADER = Uint8Array.of(0, 0x61, 0x73, 0x6d, 1, 0, 0, 0);
const TYPE_SECTION = 1;
const IMPORT_SECTION = 2;
const VALUE_TYPES = new Map([
    [0x7f, 'i32'],
    [0x7e, 'i64'],
    [0x7d, 'f32'],
    [0x7c, 'f64'],
    [0x7b, 'v128'],
    [0x70, 'funcref'],
    [0x6f, 'externref'],
]);
const utf8 = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });

class WasmReader {
    #offset = 0;

    /** @param {Uint8Array} bytes */
    constructor(bytes) {
        this.bytes = bytes;
    }

    get atEnd() {
        return this.#offset === this.bytes.length;
    }

    readByte() {
        const byte = this.bytes[this.#offset++];
        if (byte === undefined) {
            throw new Error('Truncated WebAssembly data');
        }
        return byte;
    }

    /** @param {number} length */
    readBytes(length) {
        const start = this.#offset;
        this.#offset += length;
        if (this.#offset > this.bytes.length) {
            throw new Error('Truncated WebAssembly data');
        }
        return this.bytes.subarray(start, this.#offset);
    }

    readU32() {
        let value = 0;
        for (let shift = 0; shift < 28; shift += 7) {
            const byte = this.readByte();
            value += (byte & 0x7f) * 2 ** shift;
            if (byte < 0x80) {
                return value;
            }
        }
        const last = this.readByte();
        if (last > 0x0f) {
            throw new Error('Invalid WebAssembly u32 LEB128');
        }
        return value + last * 2 ** 28;
    }

    /** @template T @param {() => T} readEntry @returns {T[]} */
    readVector(readEntry) {
        const count = this.readU32();
        const entries = [];
        for (let index = 0; index < count; index++) {
            entries.push(readEntry());
        }
        return entries;
    }

    readName() {
        return utf8.decode(this.readBytes(this.readU32()));
    }

    readValueType() {
        const code = this.readByte();
        const type = VALUE_TYPES.get(code);
        if (type === undefined) {
            throw new Error(`Unsupported WebAssembly value type 0x${code.toString(16)}`);
        }
        return type;
    }

    /** @param {boolean} memory */
    readLimits(memory) {
        const flags = this.readByte();
        if (flags !== 0 && flags !== 1 && !(memory && flags === 3)) {
            throw new Error(`Unsupported WebAssembly ${memory ? 'memory' : 'table'} limits flags ${flags}`);
        }
        const min = this.readU32();
        const max = flags & 1 ? this.readU32() : null;
        if (max !== null && max < min) {
            throw new Error('WebAssembly limits maximum is below the minimum');
        }
        return { min, max, shared: flags === 3 };
    }

    /** @returns {IFunctionSignature} */
    readFunctionType() {
        if (this.readByte() !== 0x60) {
            throw new Error('Unsupported WebAssembly non-function type in the Type section');
        }
        return {
            params: this.readVector(() => this.readValueType()),
            results: this.readVector(() => this.readValueType()),
        };
    }

    /** @param {IFunctionSignature[]} types @returns {IWasmImport} */
    readImport(types) {
        const module = this.readName();
        const name = this.readName();
        const kind = this.readByte();
        switch (kind) {
            case 0: {
                const index = this.readU32();
                const signature = types[index];
                if (signature === undefined) {
                    throw new Error(`Unknown WebAssembly function type index ${index}`);
                }
                return { module, name, kind: 'function', signature };
            }
            case 1: {
                const element = this.readValueType();
                if (element !== 'funcref' && element !== 'externref') {
                    throw new Error(`Unsupported WebAssembly table element type ${element}`);
                }
                const { min, max } = this.readLimits(false);
                return { module, name, kind: 'table', signature: { element, min, max } };
            }
            case 2:
                return { module, name, kind: 'memory', signature: this.readLimits(true) };
            case 3: {
                const type = this.readValueType();
                const mutable = this.readByte();
                if (mutable > 1) {
                    throw new Error(`Invalid WebAssembly global mutability ${mutable}`);
                }
                return { module, name, kind: 'global', signature: { type, mutable: mutable === 1 } };
            }
            default:
                throw new Error(`Unsupported WebAssembly import kind ${kind}`);
        }
    }
}

/**
 * Reads the Type and Import sections of the shipped wasm32 binaries. Other
 * sections are skipped by length. Unsupported type or import encodings fail.
 * @param {Uint8Array} bytes
 * @returns {IWasmImport[]}
 */
export function parseWasmImports(bytes) {
    const reader = new WasmReader(bytes);
    const header = reader.readBytes(WASM_HEADER.length);
    if (!WASM_HEADER.every((byte, index) => byte === header[index])) {
        throw new Error('Invalid WebAssembly magic or version');
    }

    /** @type {IFunctionSignature[]} */
    let types = [];
    /** @type {IWasmImport[]} */
    let imports = [];
    let lastRelevantSectionId = 0;
    while (!reader.atEnd) {
        const id = reader.readByte();
        const payload = reader.readBytes(reader.readU32());
        if (id !== TYPE_SECTION && id !== IMPORT_SECTION) {
            continue;
        }
        if (id <= lastRelevantSectionId) {
            throw new Error('Duplicate or out-of-order WebAssembly Type or Import section');
        }
        lastRelevantSectionId = id;
        const section = new WasmReader(payload);
        if (id === TYPE_SECTION) {
            types = section.readVector(() => section.readFunctionType());
        } else {
            imports = section.readVector(() => section.readImport(types));
        }
        if (!section.atEnd) {
            throw new Error(`Trailing data in WebAssembly section ${id}`);
        }
    }
    return imports;
}

/**
 * @param {string} module
 * @param {[name: string, params: string, results: string][]} imports Space-separated WebAssembly value types.
 * @returns {IWasmImport[]}
 */
function functions(module, imports) {
    return imports.map(([name, params, results]) => ({
        module,
        name,
        kind: 'function',
        signature: {
            params: params ? params.split(' ') : [],
            results: results ? results.split(' ') : [],
        },
    }));
}

// These are the imports in the staged binaries. Keep the contracts explicit so
// an engine ABI change requires a reviewed edit. Emscripten names in module "a"
// are case-sensitive and may be reassigned by a toolchain or engine upgrade.
/** @type {Map<string, IWasmImport[]>} */
const IMPORT_CONTRACTS = new Map([
    [
        'evb-djvulibre.wasm',
        functions('a', [
            ['a', '', 'i32'],
            ['b', 'i32 i32 i32', 'i32'],
            ['c', 'i32 i32', ''],
            ['d', 'i32 i32 i32 i32', ''],
            ['e', 'i32', 'i32'],
            ['f', 'i32', ''],
            ['g', 'i32 i32 i32', ''],
            ['h', 'i32 i32 i32 i32 i32 i32 i32', 'i32'],
            ['i', 'i32 i32', 'i32'],
            ['j', 'i32 i32 i32 i32', 'i32'],
            ['k', 'i32 i32 i32 i32 i32', ''],
            ['l', 'i32 i32 i32', ''],
            ['m', 'i32 i32 i32 i32 i32', 'i32'],
            ['n', 'i32', ''],
            ['o', 'i32', 'i32'],
            ['p', 'i32 i32 i32', 'i32'],
            ['q', 'i32 i32 i32 i32 i32 i32', ''],
            ['r', 'i32', 'i32'],
            ['s', 'i32', 'i32'],
            ['t', 'i32 i32', 'i32'],
            ['u', 'i32 i32 i32 i32', 'i32'],
            ['v', '', ''],
            ['w', 'i32 i32 i32 i32 i32 i32 i32', ''],
            ['x', 'i32 i32 i32 i32 i32 i32 i32 i32', ''],
            ['y', 'i32 i32 i32 i32 i32 i32', 'i32'],
            ['z', 'i32 i32 i32 i32 i32 f64 i32', ''],
            ['A', 'i32 i32 i32 i32 i32 i32 i32 i32 i32', 'i32'],
            ['B', 'i32', 'i32'],
            ['C', 'i32 i32 i32 i32', 'i32'],
            ['D', '', 'f64'],
            ['E', 'i32 i32 i32 i32', 'i32'],
            ['F', 'i32 i32 i32', 'i32'],
            ['G', 'i32 i32 i32 i32', 'f64'],
            ['H', 'i32 i32 i32 i32 i32 f64 i32', 'i32'],
            ['I', 'i32 i32 i32 i32 i32 i32 f64 i32', ''],
            ['J', 'i32 i32 f64 i32', ''],
            ['K', 'i32 i32', 'i64'],
            ['L', '', ''],
            ['M', 'i32', 'i32'],
            ['N', '', ''],
            ['O', 'i32 i64 i32 i32', 'i32'],
            ['P', '', 'i32'],
            ['Q', 'i32 i32', 'i32'],
            ['R', 'i32 i32', 'i32'],
            ['S', 'i32 i32', 'i32'],
            ['T', 'i32', 'i32'],
            ['U', 'i32', 'i32'],
            ['V', 'i32 i32 i32 i32', 'i32'],
            ['W', 'i32 i32 i32', 'i32'],
            ['X', 'i32', ''],
            ['Y', 'i32 i32 i32 i32 i32', 'i32'],
            ['Z', 'i32 i32 i32 i32 i32 i32 i32 i32 i32 i32', ''],
            ['_', 'i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32', ''],
            ['$', 'i32 i32 f32', 'f32'],
            ['aa', 'i32 i32 i32 f32', ''],
            ['ba', 'i32 f64 i32 i32', ''],
            ['ca', 'i32 f64 i32 i32 i32', ''],
            ['da', 'i32 i32 i32 i32 i32 f64', ''],
            ['ea', '', ''],
        ]),
    ],
    [
        'evb-pdf-image-combine-host.wasm',
        functions('evb_host', [
            ['evb_host_input_close', 'i32', 'i32'],
            ['evb_host_progress', 'i32 i32', 'i32'],
            ['evb_host_last_error', 'i32 i32', 'i32'],
            ['evb_host_input_read', 'i32 f64 i32 i32', 'i32'],
            ['evb_host_input_open', 'i32', 'i32'],
            ['evb_host_input_len', 'i32', 'f64'],
            ['evb_host_sink_write', 'f64 i32 i32', 'i32'],
            ['evb_host_sink_zero_fill', 'f64 f64', 'i32'],
        ]),
    ],
    [
        'evb-pdf-page-ops.wasm',
        functions('evb_host', [
            ['evb_host_source_read', 'i32 f64 i32 i32', 'i32'],
            ['evb_host_sink_write', 'f64 i32 i32', 'i32'],
            ['evb_host_sink_read', 'f64 i32 i32', 'i32'],
            ['evb_host_source_copy', 'i32 f64 f64 f64', 'i32'],
            ['evb_host_random_fill', 'i32 i32', 'i32'],
            ['evb_host_source_len', 'i32', 'f64'],
        ]),
    ],
    [
        'evb-pdf-reader.wasm',
        functions('evb_host', [
            ['evb_host_source_read', 'i32 f64 i32 i32', 'i32'],
            ['evb_host_source_len', 'i32', 'f64'],
        ]),
    ],
    ['evb-pdf-search.wasm', []],
    ['evb-pdf-tile.wasm', []],
    [
        'evb-qpdf.wasm',
        functions('a', [
            ['a', '', 'i32'],
            ['b', 'i32 i32', 'i32'],
            ['c', 'i32 i32 i32', 'i32'],
            ['d', 'i32 i32 i32 i32', ''],
            ['e', 'i32 i32 i32', ''],
            ['f', 'i32', ''],
            ['g', 'i32 i32 i32 i32 i32', ''],
            ['h', 'i32', ''],
            ['i', 'i32', 'i32'],
            ['j', 'i32 i32 i32 i32', 'i32'],
            ['k', 'i32 i32', ''],
            ['l', 'i32 i32 i32 i32 i32 i32 i32 i32 i32', ''],
            ['m', 'i32 i32 i32 i32 i32 i32', ''],
            ['n', 'i32 i32 i32', ''],
            ['o', 'i32 i32', 'i64'],
            ['p', 'i32', 'i32'],
            ['q', 'i32 i32 i64', ''],
            ['r', 'i32 i32 i32 i32 i32 i32 i32', ''],
            ['s', 'i32 i32 i32 i32 i32', 'i32'],
            ['t', 'i32 i32 i64 i32', ''],
            ['u', 'i32', 'i32'],
            ['v', 'i32 i32 i32 i32 i64 i32', ''],
            ['w', 'i32 i32 i32 i32 i32 i32', 'i32'],
            ['x', 'i32 i64', ''],
            ['y', 'i32', 'i32'],
            ['z', 'i32 i32 i32 i32 i32 i32 i32 i32', ''],
            ['A', '', ''],
            ['B', 'i32 i32 i64', 'i32'],
            ['C', 'i32 i32 i32 i32 i32 i32 i32', 'i32'],
            ['D', 'i32 i32', 'i32'],
            ['E', 'i32 i32 i32 i32 i32 i64 i32', 'i32'],
            ['F', 'i32 i32 i64 i32 i32', ''],
            ['G', 'i32 i32 f64 i32 i32', ''],
            ['H', 'i32 i32 i32 i64 i32', ''],
            ['I', 'i32 i32 i32 i32 i32 i32 i32 i32', 'i32'],
            ['J', 'i32 i32 i32 i32 i32 i64 i32 i32', 'i32'],
            ['K', 'i32 i32 i32 i32 i32 i32 i32 i32 i32 i32', ''],
            ['L', 'i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32', ''],
            ['M', 'i32 i32 i32 i32 i64 i64 i32', ''],
            ['N', 'i32 i32 i32 i32 i32 i64 i32', ''],
            ['O', 'i32', ''],
            ['P', 'i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32', ''],
            ['Q', 'i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32', 'i32'],
            ['R', 'i32 i32 i32 i64 i32 i32', ''],
            ['S', 'i32 i32', 'f64'],
            ['T', 'i32 i32 i32 i32 i32 i32 i64 i32 i32 i64 i64 i32', 'i64'],
            ['U', 'i32 i32 i32 i32 i64 i32 i32 i32 i32 i64 i32 i64 i64 i32 i32', 'i64'],
            ['V', 'i32 i32 i32 i32 i32 i32 i32 i32 i32', 'i32'],
            ['W', 'i32 i32 i32 i64', ''],
            ['X', 'i32 i32 i64 i64 i64 i32', ''],
            ['Y', 'i32 i32 i32 i32 i64', 'i32'],
            ['Z', 'i32 i32 i32 i32', 'f64'],
            ['_', 'i32 i32 i32 i32', 'f32'],
            ['$', 'i32 i32 i32 i32 i32 i64', 'i32'],
            ['aa', 'i32', 'i32'],
            ['ba', 'i32 i32 i32 i32', 'i32'],
            ['ca', 'i32 i32 i32', 'i32'],
            ['da', 'i32 i32 i64 i32', 'i64'],
            ['ea', 'i32 i32 f64', 'i32'],
            ['fa', 'i32 i32 i32', 'i64'],
            ['ga', 'i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32', 'i32'],
            ['ha', 'i32 i32 i32 i64 i32 i32', 'i32'],
            ['ia', '', ''],
            ['ja', 'i32 i32 i32 i32 i64', ''],
            ['ka', 'i32 i32 i32 i32 i32 f64', 'i32'],
            ['la', '', 'i32'],
            ['ma', '', ''],
            ['na', 'i32', 'i32'],
            ['oa', 'i32 i32 i32', 'i32'],
            ['pa', 'i32 i32', 'i32'],
            ['qa', 'i32 i32 i32 i32', 'i32'],
            ['ra', '', ''],
            ['sa', 'i64 i32', 'i32'],
            ['ta', 'i32 i64 i32 i32', 'i32'],
            ['ua', 'i32 i32', 'i32'],
            ['va', 'i32 i32', 'i32'],
            ['wa', 'i32 i32 i32 i32', 'i32'],
            ['xa', 'i32 i32 i32', 'i32'],
            ['ya', 'i32 i32 i32 i32', 'i32'],
            ['za', '', 'f64'],
            ['Aa', 'i32 i32 i32 i32', ''],
            ['Ba', 'i32 i32 i64 i32 i32', 'i64'],
            ['Ca', 'i32 i32 i64', 'i64'],
            ['Da', 'i32 i32 i32 i64', 'i32'],
            ['Ea', 'i32 f64', ''],
            ['Fa', 'i32 i32 i32', 'f64'],
            ['Ga', 'i32 i32 i32 i64 i64', ''],
            ['Ha', 'i32 i32 i32 i64 i32 i32 i32 i32 i32 i32', 'i32'],
            ['Ia', 'i32', 'i64'],
            ['Ja', 'i32 i32 i32 i32', 'i32'],
            ['Ka', 'i32 i32 i64 i32 i32', 'i32'],
            ['La', 'i32 i32 i32 i32', 'i64'],
            ['Ma', 'i32 i32 i32 i32 i32 i64 i32 i32 i32 i32 i32 i32', 'i32'],
        ]),
    ],
    ['evb-raster-io.wasm', []],
    [
        'evb-scan-cleanup-threads.wasm',
        [
            { module: 'env', name: 'memory', kind: 'memory', signature: { min: 96, max: 65536, shared: true } },
            ...functions('env', [['evb_progress', 'i32 i32 i32', '']]),
            ...functions('wasi_snapshot_preview1', [
                ['clock_time_get', 'i32 i64 i32', 'i32'],
                ['fd_write', 'i32 i32 i32 i32', 'i32'],
                ['sched_yield', '', 'i32'],
                ['random_get', 'i32 i32', 'i32'],
                ['environ_get', 'i32 i32', 'i32'],
                ['environ_sizes_get', 'i32 i32', 'i32'],
                ['proc_exit', 'i32', ''],
            ]),
            ...functions('wasi', [['thread-spawn', 'i32', 'i32']]),
        ],
    ],
    [
        'evb-scan-cleanup.wasm',
        functions('env', [
            ['evb_now_ms', '', 'f64'],
            ['evb_progress', 'i32 i32 i32', ''],
        ]),
    ],
    [
        'evb-tesseract.wasm',
        functions('a', [
            ['a', 'i32 i32 i32', ''],
            ['b', 'i32', 'i32'],
            ['c', 'i32', ''],
            ['d', 'i32 i32 i32', 'i32'],
            ['e', 'i32 i32 i32 i32', 'i32'],
            ['f', 'i32 i32 i32 i32', 'i32'],
            ['g', 'i32 i32 i32', 'i32'],
            ['h', '', 'f64'],
            ['i', 'i32 i64 i32', 'i32'],
            ['j', '', ''],
            ['k', 'i32', 'i32'],
            ['l', 'i32', 'i32'],
            ['m', 'i32 i32 i32', 'i32'],
            ['n', 'i32 i32 i32', 'i32'],
            ['o', 'i64 i32', 'i32'],
            ['p', 'i64 i32', 'i32'],
            ['q', 'i32', 'i64'],
            ['r', 'i32', ''],
            ['s', 'i32 i32 i32 i32', ''],
            ['t', 'i32 i64 i32 i32', 'i32'],
            ['u', 'i32 i32', 'i32'],
            ['v', 'i32 i32', 'i32'],
            ['w', 'i32 i32', 'i32'],
            ['x', 'i32 i32', 'i32'],
            ['y', 'i32 i32 i32 i32', 'i32'],
            ['z', 'i32 i32', 'i32'],
            ['A', 'i32 i32 i32 i32', 'i32'],
        ]),
    ],
    [
        'evb-tesseract-threads.wasm',
        [
            { module: 'a', name: 'a', kind: 'memory', signature: { min: 1024, max: 65536, shared: true } },
            ...functions('a', [
                ['b', 'i32 i32 i32', ''],
                ['c', 'i32', ''],
                ['d', 'i32', 'i32'],
                ['e', '', 'f64'],
                ['f', 'i32', ''],
                ['g', '', ''],
                ['h', 'i32 i32 i32 i32 i32 i32 i32', 'f64'],
                ['i', 'i32 i32 i32 i32', 'i32'],
                ['j', 'i32 i32 i32', 'i32'],
                ['k', 'i32 i32 i32 i32', 'i32'],
                ['l', '', ''],
                ['m', 'i32', ''],
                ['n', '', 'f64'],
                ['o', 'i32 i64 i32', 'i32'],
                ['p', 'i32', 'i32'],
                ['q', 'i32 i32', ''],
                ['r', 'i32', 'i32'],
                ['s', 'i32 i32 i32', 'i32'],
                ['t', 'i32 i32 i32', 'i32'],
                ['u', 'i32 i32 i32 i32', 'i32'],
                ['v', '', ''],
                ['w', 'i64 i32', 'i32'],
                ['x', 'i64 i32', 'i32'],
                ['y', 'i32', 'i64'],
                ['z', 'i32 i32 i32 i32', ''],
                ['A', 'i32 i64 i32 i32', 'i32'],
                ['B', 'i32', ''],
                ['C', 'i32', ''],
                ['D', 'i32 i32', 'i32'],
                ['E', 'i32', ''],
                ['F', 'i32 i32', 'i32'],
                ['G', 'i32 i32', 'i32'],
                ['H', 'i32 i32', 'i32'],
                ['I', 'i32 i32 i32 i32', 'i32'],
                ['J', 'i32 i32', 'i32'],
                ['K', 'i32 i32 i32 i32', 'i32'],
                ['L', 'i32 i32 i32', 'i32'],
            ]),
        ],
    ],
]);

/** @param {IImportName} entry */
function importKey({ module, name }) {
    return JSON.stringify([module, name]);
}

/** @param {IImportName} entry */
function importLabel({ module, name }) {
    return `${JSON.stringify(module)}.${JSON.stringify(name)}`;
}

/** @param {IWasmImport} entry */
function describeSignature({ kind, signature }) {
    return `${kind} ${JSON.stringify(signature)}`;
}

/**
 * Checks an exact inventory. Import order and Type section indices can change
 * without changing the host ABI. Duplicate imports still fail.
 * @param {string} engineFileName Canonical engine filename, e.g. evb-tesseract.wasm.
 * @param {Uint8Array} bytes
 */
export function assertWasmImportContract(engineFileName, bytes) {
    const contract = IMPORT_CONTRACTS.get(engineFileName);
    if (contract === undefined) {
        throw new Error(`No reviewed WASM import contract for ${engineFileName}`);
    }

    let imports;
    try {
        imports = parseWasmImports(bytes);
    } catch (error) {
        throw new Error(`${engineFileName}: ${error instanceof Error ? error.message : String(error)}`, { cause: error });
    }

    const remaining = new Map(contract.map((entry) => [importKey(entry), entry]));
    const differences = [];
    for (const entry of imports) {
        const key = importKey(entry);
        const expected = remaining.get(key);
        if (expected === undefined) {
            differences.push(`unexpected import ${importLabel(entry)} (${describeSignature(entry)})`);
            continue;
        }
        remaining.delete(key);
        if (entry.kind !== expected.kind || !isDeepStrictEqual(entry.signature, expected.signature)) {
            differences.push(
                `changed import ${importLabel(entry)}: expected ${describeSignature(expected)}, found ${describeSignature(entry)}`,
            );
        }
    }
    for (const entry of remaining.values()) {
        differences.push(`missing import ${importLabel(entry)} (${describeSignature(entry)})`);
    }
    if (differences.length > 0) {
        throw new Error(`${engineFileName} import contract mismatch:\n  ${differences.join('\n  ')}`);
    }
}
