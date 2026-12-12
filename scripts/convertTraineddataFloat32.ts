import { readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const TESSDATA_LSTM = 17;
const TESSDATA_LSTM_UNICHARSET = 21;
const TESSDATA_LSTM_RECODER = 22;

const WEIGHT_FLAG_INT8 = 1;
const WEIGHT_FLAG_DOUBLE = 128;

const NETWORK_FLAG_LAYER_SPECIFIC_LR = 64;
const TRAINING_STATE_DISABLED = 0;
const TRAINING_STATE_ENABLED = 1;
const TRAINING_STATE_TEMP_DISABLE = 2;

const MAX_PLUMBING_CHILDREN = 10_000;
const MAX_STRING_BYTES = 1_000_000;
const MAX_LEARNING_RATES = 10_000;
const MAX_MATRIX_DIM = 100_000;
const MAX_MATRIX_ELEMENTS = 100_000_000;

// Tesseract 5.5.3 Network::kTypeNames (src/lstm/network.cpp).
const NETWORK_TYPE_NAMES = [
    'Invalid',
    'Input',
    'Convolve',
    'Maxpool',
    'Parallel',
    'Replicated',
    'ParBidiLSTM',
    'DepParUDLSTM',
    'Par2dLSTM',
    'Series',
    'Reconfig',
    'RTLReversed',
    'TTBReversed',
    'XYTranspose',
    'LSTM',
    'SummLSTM',
    'Logistic',
    'LinLogistic',
    'LinTanh',
    'Tanh',
    'Relu',
    'Linear',
    'Softmax',
    'SoftmaxNoCTC',
    'LSTMSoftmax',
    'LSTMBinarySoftmax',
    'TensorFlow',
] as const;

const PLUMBING_TYPES = new Set<string>([
    'Parallel',
    'Replicated',
    'ParBidiLSTM',
    'DepParUDLSTM',
    'Par2dLSTM',
    'Series',
    'RTLReversed',
    'TTBReversed',
    'XYTranspose',
]);

const TWO_INT_TYPES = new Set<string>(['Convolve', 'Maxpool', 'Reconfig']);

const LSTM_TYPES = new Set<string>(['LSTM', 'SummLSTM', 'LSTMSoftmax', 'LSTMBinarySoftmax']);

const FULLY_CONNECTED_TYPES = new Set<string>(['Logistic', 'LinLogistic', 'LinTanh', 'Tanh', 'Relu', 'Linear', 'Softmax', 'SoftmaxNoCTC']);

interface ITessdataContainer {
    entries: number;
    offsets: bigint[];
    components: Map<number, Uint8Array>;
}

interface IWeightMatrixSpan {
    modeOffset: number;
    mode: number;
    dim1: number;
    dim2: number;
    emptyOffset: number;
    weightsOffset: number;
    endOffset: number;
}

interface IParsedLstm {
    matrices: IWeightMatrixSpan[];
    totalWeights: number;
}

function parseTessdataContainer(bytes: Uint8Array): ITessdataContainer {
    if (bytes.byteLength < 4) {
        throw new Error('Traineddata file is truncated: missing entry count');
    }
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const entries = view.getInt32(0, true);
    if (entries <= 0 || entries > 64) {
        throw new Error(`Invalid traineddata entry count: ${entries}`);
    }
    const headerBytes = 4 + entries * 8;
    if (headerBytes > bytes.byteLength) {
        throw new Error('Traineddata file is truncated: incomplete offset table');
    }
    const offsets: bigint[] = [];
    for (let i = 0; i < entries; i += 1) {
        offsets.push(view.getBigInt64(4 + i * 8, true));
    }
    const components = new Map<number, Uint8Array>();
    let previousOffset = headerBytes - 1;
    for (let i = 0; i < entries; i += 1) {
        const rawStart = offsets[i]!;
        if (rawStart < 0n) {
            if (rawStart !== -1n) {
                throw new Error(`Invalid negative offset for component ${i}: ${rawStart.toString()}`);
            }
            continue;
        }
        const start = Number(rawStart);
        if (!Number.isSafeInteger(start) || start <= previousOffset || start > bytes.byteLength) {
            throw new Error(`Out-of-order or out-of-range offset for component ${i}: ${rawStart.toString()}`);
        }
        let end = bytes.byteLength;
        for (let j = i + 1; j < entries; j += 1) {
            if (offsets[j]! >= 0n) {
                end = Number(offsets[j]!);
                break;
            }
        }
        if (!Number.isSafeInteger(end) || end < start || end > bytes.byteLength) {
            throw new Error(`Invalid component span [${start}, ${end}) for component ${i}`);
        }
        previousOffset = start;
        components.set(i, bytes.subarray(start, end));
    }
    return { entries, offsets, components };
}

function buildTessdataContainer(entries: number, components: ReadonlyMap<number, Uint8Array>): Uint8Array {
    const headerBytes = 4 + entries * 8;
    let totalBytes = headerBytes;
    for (let i = 0; i < entries; i += 1) {
        const component = components.get(i);
        if (component) {
            totalBytes += component.byteLength;
        }
    }
    const out = new Uint8Array(totalBytes);
    const view = new DataView(out.buffer, out.byteOffset, out.byteLength);
    view.setInt32(0, entries, true);
    let cursor = headerBytes;
    for (let i = 0; i < entries; i += 1) {
        const component = components.get(i);
        if (!component) {
            view.setBigInt64(4 + i * 8, -1n, true);
            continue;
        }
        view.setBigInt64(4 + i * 8, BigInt(cursor), true);
        out.set(component, cursor);
        cursor += component.byteLength;
    }
    return out;
}

class LstmReader {
    readonly bytes: Uint8Array;
    readonly view: DataView;
    offset = 0;

    constructor(bytes: Uint8Array) {
        this.bytes = bytes;
        this.view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    }

    ensure(count: number, context: string) {
        if (count < 0 || this.offset + count > this.bytes.byteLength) {
            throw new Error(`Truncated LSTM stream while reading ${context} at offset ${this.offset}`);
        }
    }

    readUint8(context: string) {
        this.ensure(1, context);
        const value = this.view.getUint8(this.offset);
        this.offset += 1;
        return value;
    }

    readInt8(context: string) {
        this.ensure(1, context);
        const value = this.view.getInt8(this.offset);
        this.offset += 1;
        return value;
    }

    readInt32(context: string) {
        this.ensure(4, context);
        const value = this.view.getInt32(this.offset, true);
        this.offset += 4;
        return value;
    }

    readUint32(context: string) {
        this.ensure(4, context);
        const value = this.view.getUint32(this.offset, true);
        this.offset += 4;
        return value;
    }

    readString(context: string) {
        const len = this.readUint32(`${context} length`);
        if (len > MAX_STRING_BYTES) {
            throw new Error(`Unreasonable string length ${len} while reading ${context}`);
        }
        this.ensure(len, `${context} bytes`);
        const text = new TextDecoder('ascii').decode(this.bytes.subarray(this.offset, this.offset + len));
        this.offset += len;
        return text;
    }

    skip(count: number, context: string) {
        this.ensure(count, context);
        this.offset += count;
    }
}

function ceilLog2(n: number) {
    let result = 0;
    let value = 1;
    while (value < n) {
        value <<= 1;
        result += 1;
    }
    return result;
}

function parseLstmComponent(lstmBytes: Uint8Array, expectedPrecision: 'f64' | 'f32'): IParsedLstm {
    const reader = new LstmReader(lstmBytes);
    const matrices: IWeightMatrixSpan[] = [];
    let totalWeights = 0;
    const elemBytes = expectedPrecision === 'f64' ? 8 : 4;

    const parseWeightMatrix = (context: string): IWeightMatrixSpan => {
        const modeOffset = reader.offset;
        const mode = reader.readUint8(`${context} mode`);
        if ((mode & WEIGHT_FLAG_INT8) !== 0) {
            throw new Error(`Refusing int8 WeightMatrix (${context}) at offset ${modeOffset}`);
        }
        const hasDouble = (mode & WEIGHT_FLAG_DOUBLE) !== 0;
        if (expectedPrecision === 'f64' && !hasDouble) {
            throw new Error(`WeightMatrix (${context}) at offset ${modeOffset} is missing kDoubleFlag (already converted?)`);
        }
        if (expectedPrecision === 'f32' && hasDouble) {
            throw new Error(`Converted WeightMatrix (${context}) at offset ${modeOffset} still carries kDoubleFlag`);
        }
        const dim1 = reader.readInt32(`${context} dim1`);
        const dim2 = reader.readInt32(`${context} dim2`);
        if (dim1 <= 0 || dim2 <= 0 || dim1 > MAX_MATRIX_DIM || dim2 > MAX_MATRIX_DIM) {
            throw new Error(`Invalid WeightMatrix dimensions ${dim1}x${dim2} (${context})`);
        }
        const count = dim1 * dim2;
        if (count > MAX_MATRIX_ELEMENTS) {
            throw new Error(`WeightMatrix element count ${count} exceeds limit (${context})`);
        }
        const emptyOffset = reader.offset;
        reader.skip(elemBytes, `${context} empty_`);
        const emptyValue =
            expectedPrecision === 'f64' ? reader.view.getFloat64(emptyOffset, true) : reader.view.getFloat32(emptyOffset, true);
        if (emptyValue !== 0) {
            throw new Error(`Refusing WeightMatrix (${context}) with nonzero empty_ value ${emptyValue}`);
        }
        const weightsOffset = reader.offset;
        reader.skip(count * elemBytes, `${context} weights`);
        const span: IWeightMatrixSpan = {
            modeOffset,
            mode,
            dim1,
            dim2,
            emptyOffset,
            weightsOffset,
            endOffset: reader.offset,
        };
        matrices.push(span);
        totalWeights += count;
        return span;
    };

    const parseNetwork = (depth: number): void => {
        if (depth > 64) {
            throw new Error('LSTM network nesting depth exceeds limit');
        }
        const typeCode = reader.readInt8('Network type code');
        let typeName: string;
        if (typeCode === 0) {
            typeName = reader.readString('Network type name');
        } else if (typeCode > 0 && typeCode < NETWORK_TYPE_NAMES.length) {
            typeName = NETWORK_TYPE_NAMES[typeCode]!;
        } else {
            throw new Error(`Unknown NetworkType code: ${typeCode}`);
        }

        const training = reader.readInt8(`${typeName} training`);
        if (training === TRAINING_STATE_ENABLED) {
            throw new Error(`Refusing training-enabled layer (${typeName}) with training=${training}`);
        }
        if (training !== TRAINING_STATE_DISABLED && training !== TRAINING_STATE_TEMP_DISABLE) {
            throw new Error(`Invalid training state ${training} in layer ${typeName}`);
        }
        reader.readInt8(`${typeName} needs_to_backprop`);
        const networkFlags = reader.readInt32(`${typeName} network_flags`);
        const ni = reader.readInt32(`${typeName} ni`);
        const no = reader.readInt32(`${typeName} no`);
        const numWeights = reader.readInt32(`${typeName} num_weights`);
        if (ni < 0 || no < 0 || numWeights < 0) {
            throw new Error(`Invalid layer parameters in ${typeName}: ni=${ni} no=${no} num_weights=${numWeights}`);
        }
        const name = reader.readString(`${typeName} name`);

        if (PLUMBING_TYPES.has(typeName)) {
            const count = reader.readUint32(`${typeName}(${name}) stack size`);
            if (count > MAX_PLUMBING_CHILDREN) {
                throw new Error(`Plumbing child count ${count} exceeds limit in ${typeName}(${name})`);
            }
            for (let i = 0; i < count; i += 1) {
                parseNetwork(depth + 1);
            }
            if ((networkFlags & NETWORK_FLAG_LAYER_SPECIFIC_LR) !== 0) {
                const lrCount = reader.readUint32(`${typeName}(${name}) learning_rates size`);
                if (lrCount > MAX_LEARNING_RATES) {
                    throw new Error(`learning_rates count ${lrCount} exceeds limit in ${typeName}(${name})`);
                }
                reader.skip(lrCount * 4, `${typeName}(${name}) learning_rates`);
            }
            return;
        }
        if (typeName === 'Input') {
            // StaticShape: batch, height, width, depth, loss_type (5 x int32).
            reader.skip(20, `Input(${name}) StaticShape`);
            return;
        }
        if (TWO_INT_TYPES.has(typeName)) {
            reader.skip(8, `${typeName}(${name}) params`);
            return;
        }
        if (LSTM_TYPES.has(typeName)) {
            const na = reader.readInt32(`${typeName}(${name}) na`);
            const nf = typeName === 'LSTMSoftmax' ? no : typeName === 'LSTMBinarySoftmax' ? ceilLog2(no) : 0;
            // Gates in WeightType enum order: CI, GI, GF1, GO, [GFS if 2D].
            const ci = parseWeightMatrix(`${typeName}(${name}).CI`);
            const ns = ci.dim1;
            const is2d = na - nf === ni + 2 * ns;
            parseWeightMatrix(`${typeName}(${name}).GI`);
            parseWeightMatrix(`${typeName}(${name}).GF1`);
            parseWeightMatrix(`${typeName}(${name}).GO`);
            if (is2d) {
                parseWeightMatrix(`${typeName}(${name}).GFS`);
            }
            if (typeName === 'LSTMSoftmax' || typeName === 'LSTMBinarySoftmax') {
                parseNetwork(depth + 1);
            }
            return;
        }
        if (FULLY_CONNECTED_TYPES.has(typeName)) {
            parseWeightMatrix(`${typeName}(${name})`);
            return;
        }
        throw new Error(`Unsupported LSTM layer type: ${typeName}`);
    };

    parseNetwork(0);

    // LSTMRecognizer tail (src/lstm/lstmrecognizer.cpp): network_str_,
    // 4 x int32 (training_flags_, training_iteration_, sample_iteration_, null_char_),
    // 3 x float32 (adam_beta_, learning_rate_, momentum_).
    reader.readString('LSTMRecognizer network_str_');
    reader.skip(4 * 4 + 3 * 4, 'LSTMRecognizer scalar tail');

    if (reader.offset !== lstmBytes.byteLength) {
        throw new Error(
            `LSTM component has ${lstmBytes.byteLength - reader.offset} unconsumed trailing bytes (parsed ${reader.offset} of ${lstmBytes.byteLength})`,
        );
    }
    if (matrices.length === 0) {
        throw new Error('LSTM component contains no WeightMatrix blocks');
    }
    return { matrices, totalWeights };
}

function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
    if (a.byteLength !== b.byteLength) {
        return false;
    }
    for (let i = 0; i < a.byteLength; i += 1) {
        if (a[i] !== b[i]) {
            return false;
        }
    }
    return true;
}

/**
 * Re-encodes every float64 WeightMatrix inside a `.traineddata` file's `lstm`
 * component to Tesseract's native float32 (no-`kDoubleFlag`) layout, using
 * IEEE-754 round-to-nearest-even (`Math.fround`) to match `FAST_FLOAT=ON`
 * `DoubleToFloat` bit for bit. Leaves every non-weight byte identical and
 * verifies the output in lockstep before returning.
 */
export function convertTraineddataToFloat32(inputBytes: Uint8Array): Uint8Array {
    const container = parseTessdataContainer(inputBytes);
    const inputLstm = container.components.get(TESSDATA_LSTM);
    if (!inputLstm) {
        throw new Error('Traineddata file has no LSTM component (index 17)');
    }
    if (!container.components.has(TESSDATA_LSTM_UNICHARSET) || !container.components.has(TESSDATA_LSTM_RECODER)) {
        throw new Error('Traineddata file is missing lstm-unicharset or lstm-recoder components');
    }

    const parsed = parseLstmComponent(inputLstm, 'f64');
    const savedBytes = 4 * (parsed.totalWeights + parsed.matrices.length);
    const outputLstm = new Uint8Array(inputLstm.byteLength - savedBytes);
    const inView = new DataView(inputLstm.buffer, inputLstm.byteOffset, inputLstm.byteLength);
    const outView = new DataView(outputLstm.buffer, outputLstm.byteOffset, outputLstm.byteLength);

    let inCursor = 0;
    let outCursor = 0;
    for (const matrix of parsed.matrices) {
        // Copy everything before this matrix's mode byte verbatim.
        if (matrix.modeOffset > inCursor) {
            outputLstm.set(inputLstm.subarray(inCursor, matrix.modeOffset), outCursor);
            outCursor += matrix.modeOffset - inCursor;
        }
        // Clear kDoubleFlag on mode byte.
        outView.setUint8(outCursor, matrix.mode & ~WEIGHT_FLAG_DOUBLE);
        outCursor += 1;
        // Copy dim1, dim2 verbatim (8 bytes).
        outView.setInt32(outCursor, matrix.dim1, true);
        outView.setInt32(outCursor + 4, matrix.dim2, true);
        outCursor += 8;
        // Write empty_ = 0.0f (validated === 0 during parse).
        outView.setFloat32(outCursor, 0, true);
        outCursor += 4;
        // Convert each float64 weight to float32 via Math.fround.
        const count = matrix.dim1 * matrix.dim2;
        for (let i = 0; i < count; i += 1) {
            const w64 = inView.getFloat64(matrix.weightsOffset + i * 8, true);
            if (!Number.isFinite(w64)) {
                throw new Error(`Non-finite float64 weight at offset ${matrix.weightsOffset + i * 8}`);
            }
            const w32 = Math.fround(w64);
            if (!Number.isFinite(w32)) {
                throw new Error(`Float32 overflow converting weight ${w64} at offset ${matrix.weightsOffset + i * 8}`);
            }
            outView.setFloat32(outCursor, w32, true);
            outCursor += 4;
        }
        inCursor = matrix.endOffset;
    }
    // Copy recognizer tail verbatim.
    if (inCursor < inputLstm.byteLength) {
        outputLstm.set(inputLstm.subarray(inCursor), outCursor);
        outCursor += inputLstm.byteLength - inCursor;
    }
    if (outCursor !== outputLstm.byteLength) {
        throw new Error(`Internal conversion size mismatch: wrote ${outCursor}, expected ${outputLstm.byteLength}`);
    }

    // Rebuild container with converted lstm and all other components untouched.
    const outputComponents = new Map<number, Uint8Array>(container.components);
    outputComponents.set(TESSDATA_LSTM, outputLstm);
    const outputBytes = buildTessdataContainer(container.entries, outputComponents);

    // Self-check: re-parse output in lockstep with input.
    const expectedTotalBytes = inputBytes.byteLength - savedBytes;
    if (outputBytes.byteLength !== expectedTotalBytes) {
        throw new Error(`Self-check failed: output size ${outputBytes.byteLength} !== expected ${expectedTotalBytes}`);
    }
    const verifyContainer = parseTessdataContainer(outputBytes);
    for (let i = 0; i < container.entries; i += 1) {
        if (i === TESSDATA_LSTM) {
            continue;
        }
        const origComp = container.components.get(i);
        const outComp = verifyContainer.components.get(i);
        if (Boolean(origComp) !== Boolean(outComp) || (origComp && outComp && !bytesEqual(origComp, outComp))) {
            throw new Error(`Self-check failed: non-LSTM component ${i} changed`);
        }
    }
    const verifyLstm = verifyContainer.components.get(TESSDATA_LSTM)!;
    const verified = parseLstmComponent(verifyLstm, 'f32');
    if (verified.matrices.length !== parsed.matrices.length || verified.totalWeights !== parsed.totalWeights) {
        throw new Error('Self-check failed: matrix or weight count changed');
    }

    const verifyView = new DataView(verifyLstm.buffer, verifyLstm.byteOffset, verifyLstm.byteLength);
    const scratch = new DataView(new ArrayBuffer(4));
    let prevIn = 0;
    let prevOut = 0;
    for (let m = 0; m < parsed.matrices.length; m += 1) {
        const inMat = parsed.matrices[m]!;
        const outMat = verified.matrices[m]!;
        if (!bytesEqual(inputLstm.subarray(prevIn, inMat.modeOffset), verifyLstm.subarray(prevOut, outMat.modeOffset))) {
            throw new Error(`Self-check failed: non-weight prefix mismatch before matrix ${m}`);
        }
        if (outMat.mode !== (inMat.mode & ~WEIGHT_FLAG_DOUBLE) || outMat.dim1 !== inMat.dim1 || outMat.dim2 !== inMat.dim2) {
            throw new Error(`Self-check failed: metadata mismatch on matrix ${m}`);
        }
        const count = inMat.dim1 * inMat.dim2;
        for (let i = 0; i < count; i += 1) {
            const w64 = inView.getFloat64(inMat.weightsOffset + i * 8, true);
            scratch.setFloat32(0, Math.fround(w64), true);
            const expectedBits = scratch.getUint32(0, true);
            const actualBits = verifyView.getUint32(outMat.weightsOffset + i * 4, true);
            if (actualBits !== expectedBits) {
                throw new Error(`Self-check failed: float32 bit mismatch in matrix ${m} weight ${i}`);
            }
        }
        prevIn = inMat.endOffset;
        prevOut = outMat.endOffset;
    }
    if (!bytesEqual(inputLstm.subarray(prevIn), verifyLstm.subarray(prevOut))) {
        throw new Error('Self-check failed: recognizer tail mismatch');
    }

    return outputBytes;
}

async function main() {
    const [inputPath, outputPath] = process.argv.slice(2);
    if (!inputPath || !outputPath) {
        throw new Error('Usage: node --import tsx scripts/convertTraineddataFloat32.ts <input.traineddata> <output.traineddata>');
    }
    const inputBytes = new Uint8Array(await readFile(inputPath));
    const outputBytes = convertTraineddataToFloat32(inputBytes);
    await writeFile(outputPath, outputBytes);
}

const isEntrypoint = process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isEntrypoint) {
    await main();
}
