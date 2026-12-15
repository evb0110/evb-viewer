// TessdataManager component numbers (tessdatamanager.h).
export const TRAINEDDATA_CONFIG = 0;
const LSTM_SYSTEM_DAWG = 19;
const LSTM_UNICHARSET = 21;
const DAWG_MAGIC = 42;
const DAWG_FLAG_BITS = 3;
const MARKER_FLAG = 1;
const BACKWARD_FLAG = 2;
const WORD_END_FLAG = 4;
const MAX_TRAINEDDATA_BYTES = 256 * 1024 * 1024;
const MAX_WORDS = 2_000_000;
// A corrupt dictionary can point an edge back up its own path.
const MAX_WORD_LENGTH = 256;
const MAX_EDGE_VISITS = 64_000_000;

/** One component of a `.traineddata` file, or null when the model has none. */
export function readTraineddataComponent(data: Uint8Array, index: number) {
    const view = new DataView(data.buffer, data.byteOffset, data.byteLength);
    const entries = view.getInt32(0, true);
    if (entries <= index || 4 + 8 * entries > data.byteLength) {
        return null;
    }
    const offsets = Array.from({ length: entries }, (_, entry) => Number(view.getBigInt64(4 + 8 * entry, true)));
    const start = offsets[index]!;
    if (start < 0) {
        return null;
    }
    const end = offsets.slice(index + 1).find((offset) => offset >= 0) ?? data.byteLength;
    if (start > end || end > data.byteLength) {
        throw new Error('Corrupt traineddata component table');
    }
    return data.subarray(start, end);
}

/** A model's LSTM dictionary: its SquishedDawg edges over the model's LSTM unicharset. */
interface IDawg {
    unichars: string[];
    view: DataView;
    edgeCount: number;
    /** Where an edge's flags start: the bits below hold its letter. */
    flagStart: number;
}

/** An edge's letter, flags and next node, read as two 32-bit halves. */
interface IDawgEdge {
    letter: number;
    flags: number;
    next: number;
}

function readDawg(data: Uint8Array): IDawg | null {
    if (data.byteLength > MAX_TRAINEDDATA_BYTES) {
        throw new Error('traineddata file exceeds the size limit');
    }
    const unicharsetBytes = readTraineddataComponent(data, LSTM_UNICHARSET);
    const dawgBytes = readTraineddataComponent(data, LSTM_SYSTEM_DAWG);
    if (!unicharsetBytes || !dawgBytes || dawgBytes.byteLength < 10) {
        return null;
    }

    const unicharsetLines = new TextDecoder().decode(unicharsetBytes).split('\n');
    const unichars = unicharsetLines.slice(1, 1 + Number(unicharsetLines[0])).map((line) => {
        const unichar = line.split(' ')[0] ?? '';
        return unichar === 'NULL' ? ' ' : unichar;
    });
    const view = new DataView(dawgBytes.buffer, dawgBytes.byteOffset, dawgBytes.byteLength);
    if (view.getInt16(0, true) !== DAWG_MAGIC) {
        throw new Error('traineddata dictionary has a bad magic number');
    }
    const unicharsetSize = view.getInt32(2, true);
    const edgeCount = view.getInt32(6, true);
    if (unicharsetSize <= 0 || edgeCount <= 0 || 10 + 8 * edgeCount > dawgBytes.byteLength) {
        throw new Error('traineddata dictionary is truncated');
    }
    // A positive int32 unicharset size puts `flagStart` in 1..31.
    return { unichars, view, edgeCount, flagStart: Math.ceil(Math.log2(unicharsetSize + 1)) };
}

/**
 * Reads edge `index`: a little-endian 64-bit record holding the letter in the
 * low `flagStart` bits, then the marker, backward and word-end flags, then the
 * next node, read as two 32-bit halves without BigInt.
 */
function readDawgEdge({ view, flagStart }: IDawg, index: number): IDawgEdge {
    const offset = 10 + 8 * index;
    const low = view.getUint32(offset, true);
    const high = view.getUint32(offset + 4, true);
    const nextNodeShift = flagStart + DAWG_FLAG_BITS;
    // Past 2^53 the product rounds, but it stays beyond any edge index.
    const next = nextNodeShift < 32 ? high * 2 ** (32 - nextNodeShift) + (low >>> nextNodeShift) : high >>> (nextNodeShift - 32);
    return {
        letter: (low & (2 ** flagStart - 1)) >>> 0,
        flags: ((low >>> flagStart) | (high << (32 - flagStart))) & 7,
        next,
    };
}

/**
 * The words of a model's LSTM dictionary, as Tesseract's `dawg2wordlist`
 * prints them. Null when the model carries no dictionary.
 */
export function readTraineddataWordList(data: Uint8Array): string[] | null {
    const dawg = readDawg(data);
    if (!dawg) {
        return null;
    }
    const { unichars, edgeCount } = dawg;

    // Each node's forward edges are contiguous and the last one carries the
    // marker. The traversal keeps one pending sibling per depth, in increasing
    // depth order, so its stack never holds more than a word's length.
    const words: string[] = [];
    const stackEdges = new Float64Array(MAX_WORD_LENGTH + 2);
    const stackDepths = new Int32Array(MAX_WORD_LENGTH + 2);
    let stackSize = 1;
    const prefixes: string[] = [''];
    let visits = 0;
    while (stackSize > 0) {
        stackSize--;
        const index = stackEdges[stackSize]!;
        const depth = stackDepths[stackSize]!;
        if (index >= edgeCount) {
            continue;
        }
        if (depth >= MAX_WORD_LENGTH || ++visits > MAX_EDGE_VISITS) {
            throw new Error('traineddata dictionary is corrupt: its words do not end');
        }
        const { letter, flags, next } = readDawgEdge(dawg, index);
        if ((flags & MARKER_FLAG) === 0) {
            stackEdges[stackSize] = index + 1;
            stackDepths[stackSize] = depth;
            stackSize++;
        }
        if ((flags & BACKWARD_FLAG) !== 0) {
            continue;
        }
        const word = prefixes[depth] + (unichars[letter] ?? '');
        prefixes[depth + 1] = word;
        if ((flags & WORD_END_FLAG) !== 0) {
            words.push(word);
            if (words.length > MAX_WORDS) {
                throw new Error('traineddata dictionary exceeds the word limit');
            }
        }
        if (next !== 0) {
            stackEdges[stackSize] = next;
            stackDepths[stackSize] = depth + 1;
            stackSize++;
        }
    }
    return words;
}

/** Whether a model's dictionary holds a word, spelled exactly as given. */
export interface ITraineddataLexicon {
    has(word: string): boolean;
}

/** A dictionary of a few words, like the one `syr` carries, says nothing about which words exist. */
const MIN_LEXICON_EDGES = 5_000;
/** Bigger dictionaries (`lat` carries 87 MB) are not worth holding for a lookup. */
const MAX_LEXICON_BYTES = 16 * 1024 * 1024;

/**
 * A model's LSTM dictionary for lookups, walked where it lies instead of
 * listed: a copy of its edges, a few MB, and microseconds a word. Null when
 * the model carries no dictionary worth asking.
 */
export function openTraineddataLexicon(data: Uint8Array): ITraineddataLexicon | null {
    const read = readDawg(data);
    if (!read || read.edgeCount < MIN_LEXICON_EDGES || read.view.byteLength > MAX_LEXICON_BYTES) {
        return null;
    }
    // A copy lets the model's file go once the engine has it.
    const bytes = new Uint8Array(read.view.buffer, read.view.byteOffset, read.view.byteLength).slice();
    const dawg: IDawg = { ...read, view: new DataView(bytes.buffer) };
    // A word reads as unichars, a few of which span several code points, so
    // each step tries every edge of the node whose unichar continues the word.
    const reads = (word: string, node: number, at: number, depth: number): boolean => {
        if (node >= dawg.edgeCount || depth >= MAX_WORD_LENGTH) {
            return false;
        }
        for (let index = node; index < dawg.edgeCount; index++) {
            const { letter, flags, next } = readDawgEdge(dawg, index);
            const unichar = dawg.unichars[letter];
            if ((flags & BACKWARD_FLAG) === 0 && unichar && word.startsWith(unichar, at)) {
                const end = at + unichar.length;
                if (end === word.length ? (flags & WORD_END_FLAG) !== 0 : next !== 0 && reads(word, next, end, depth + 1)) {
                    return true;
                }
            }
            if ((flags & MARKER_FLAG) !== 0) {
                return false;
            }
        }
        return false;
    };
    return { has: (word) => word.length > 0 && reads(word, 0, 0, 0) };
}
