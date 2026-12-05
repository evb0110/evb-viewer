// PDF.js 6 calls these ES2025+ built-ins without feature checks, and Chrome
// 128 (the extension's minimum) lacks them. The browser runtime imports this
// file before PDF.js, and scripts/copy-pdfjs-assets.mjs prepends it to the
// worker bundle, so the file must stay free of imports and exports.
// Native implementations always win: only missing methods are installed.

type TMethod = (...args: never[]) => unknown;

interface IToBase64Options {
    alphabet?: 'base64' | 'base64url';
    omitPadding?: boolean;
}

interface IFromBase64Options {
    alphabet?: 'base64' | 'base64url';
    lastChunkHandling?: 'loose';
}

interface IKeyedCollection<K, V> {
    has(key: K): boolean;
    get(key: K): V | undefined;
    set(key: K, value: V): unknown;
}

const BINARY_STRING_CHUNK = 0x8000;
const REGEXP_SYNTAX_CHARACTERS = '^$\\.*+?()[]{}|/';
const REGEXP_CONTROL_ESCAPES: Readonly<Record<string, string>> = {
    '\t': '\\t',
    '\n': '\\n',
    '\v': '\\v',
    '\f': '\\f',
    '\r': '\\r',
};
// A leading ASCII letter or digit, syntax characters, other punctuators,
// whitespace and line terminators, and lone surrogates, as RegExp.escape lists.
const REGEXP_ESCAPED_CHARACTER = /^[\dA-Za-z]|[\^$\\.*+?()[\]{}|/,\-=<>#&!%:;@~'`"\s]|[\uD800-\uDFFF]/gu;

function installMissing(target: object, name: string, method: TMethod) {
    if (typeof Reflect.get(target, name) === 'function') {
        return;
    }
    Object.defineProperty(target, name, {
        value: method,
        writable: true,
        enumerable: false,
        configurable: true,
    });
}

function readBase64Alphabet(options: {alphabet?: unknown} | undefined) {
    const alphabet = options?.alphabet ?? 'base64';
    if (alphabet !== 'base64' && alphabet !== 'base64url') {
        throw new TypeError('alphabet must be "base64" or "base64url"');
    }
    return alphabet;
}

function toHex(this: Uint8Array) {
    let hex = '';
    for (const byte of this) {
        hex += byte.toString(16).padStart(2, '0');
    }
    return hex;
}

function toBase64(this: Uint8Array, options?: IToBase64Options) {
    const alphabet = readBase64Alphabet(options);
    let binary = '';
    for (let offset = 0; offset < this.length; offset += BINARY_STRING_CHUNK) {
        binary += String.fromCharCode(...this.subarray(offset, offset + BINARY_STRING_CHUNK));
    }
    let base64 = btoa(binary);
    if (alphabet === 'base64url') {
        base64 = base64.replaceAll('+', '-').replaceAll('/', '_');
    }
    return options?.omitPadding === true ? base64.replace(/=+$/u, '') : base64;
}

function fromBase64(input: string, options?: IFromBase64Options) {
    if (typeof input !== 'string') {
        throw new TypeError('Uint8Array.fromBase64 expects a string');
    }
    const alphabet = readBase64Alphabet(options);
    if ((options?.lastChunkHandling ?? 'loose') !== 'loose') {
        throw new TypeError('This Uint8Array.fromBase64 polyfill supports only lastChunkHandling "loose"');
    }
    if (alphabet === 'base64url' && /[+/]/u.test(input)) {
        throw new SyntaxError('Invalid base64url string');
    }
    // atob implements forgiving-base64 decoding: ASCII whitespace is skipped,
    // padding is optional, and the alphabet is validated, as "loose" requires.
    let binary: string;
    try {
        binary = atob(alphabet === 'base64url' ? input.replaceAll('-', '+').replaceAll('_', '/') : input);
    } catch {
        throw new SyntaxError('Invalid base64 string');
    }
    const bytes = new Uint8Array(binary.length);
    for (let index = 0; index < binary.length; index += 1) {
        bytes[index] = binary.charCodeAt(index);
    }
    return bytes;
}

function getOrInsert<K, V>(this: IKeyedCollection<K, V>, key: K, value: V) {
    if (this.has(key)) {
        return this.get(key) as V;
    }
    this.set(key, value);
    return value;
}

function getOrInsertComputed<K, V>(this: IKeyedCollection<K, V>, key: K, callback: (key: K) => V) {
    if (typeof callback !== 'function') {
        throw new TypeError('getOrInsertComputed expects a callback function');
    }
    if (this.has(key)) {
        return this.get(key) as V;
    }
    const value = callback(key);
    this.set(key, value);
    return value;
}

// Shewchuk's exact summation (as in Python's math.fsum): `partials` holds
// non-overlapping float64 values whose exact sum is the running total, and
// the final pass rounds that exact total once, half to even.
function sumPrecise(items: Iterable<unknown>) {
    const partials: number[] = [];
    let nonFinite: number | null = null;
    let onlyNegativeZero = true;
    for (const item of items) {
        if (typeof item !== 'number') {
            throw new TypeError('Math.sumPrecise expects only numbers');
        }
        if (!Number.isFinite(item)) {
            // NaN wins, and opposite infinities produce NaN, like plain addition.
            nonFinite = nonFinite === null ? item : nonFinite + item;
            continue;
        }
        if (!Object.is(item, -0)) {
            onlyNegativeZero = false;
        }
        let x = item;
        let count = 0;
        for (const y of partials) {
            const high = x + y;
            const low = Math.abs(x) < Math.abs(y) ? x - (high - y) : y - (high - x);
            if (low !== 0) {
                partials[count] = low;
                count += 1;
            }
            x = high;
        }
        partials.length = count;
        partials.push(x);
    }
    if (nonFinite !== null) {
        return nonFinite;
    }
    if (onlyNegativeZero) {
        return -0;
    }
    let index = partials.length - 1;
    let high = partials[index] ?? 0;
    let low = 0;
    while (index > 0) {
        index -= 1;
        const x = high;
        const y = partials[index]!;
        high = x + y;
        low = y - (high - x);
        if (low !== 0) {
            break;
        }
    }
    // Round half to even across the remaining partials: when the dropped low
    // part is exactly half an ulp and the next partial points the same way,
    // the exact total lies beyond the halfway point.
    const next = index > 0 ? partials[index - 1]! : 0;
    if ((low < 0 && next < 0) || (low > 0 && next > 0)) {
        const doubled = low * 2;
        const rounded = high + doubled;
        if (doubled === rounded - high) {
            high = rounded;
        }
    }
    return high === 0 ? 0 : high;
}

function escapeRegExpCharacter(character: string) {
    if (REGEXP_SYNTAX_CHARACTERS.includes(character)) {
        return `\\${character}`;
    }
    const control = REGEXP_CONTROL_ESCAPES[character];
    if (control !== undefined) {
        return control;
    }
    const code = character.charCodeAt(0);
    return code <= 0xff ? `\\x${code.toString(16).padStart(2, '0')}` : `\\u${code.toString(16).padStart(4, '0')}`;
}

function escape(input: string) {
    if (typeof input !== 'string') {
        throw new TypeError('RegExp.escape expects a string');
    }
    return input.replace(REGEXP_ESCAPED_CHARACTER, escapeRegExpCharacter);
}

installMissing(Uint8Array.prototype, 'toHex', toHex);
installMissing(Uint8Array.prototype, 'toBase64', toBase64);
installMissing(Uint8Array, 'fromBase64', fromBase64);
installMissing(Map.prototype, 'getOrInsert', getOrInsert);
installMissing(Map.prototype, 'getOrInsertComputed', getOrInsertComputed);
installMissing(WeakMap.prototype, 'getOrInsert', getOrInsert);
installMissing(WeakMap.prototype, 'getOrInsertComputed', getOrInsertComputed);
installMissing(Math, 'sumPrecise', sumPrecise);
installMissing(RegExp, 'escape', escape);
