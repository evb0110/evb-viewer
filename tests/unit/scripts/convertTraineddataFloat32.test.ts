import { describe, expect, it } from 'vitest';
import { readTraineddataComponent, TRAINEDDATA_CONFIG } from '@ocr-core/readTraineddataWordList';
import { convertTraineddataToFloat32 } from '../../../scripts/convertTraineddataFloat32';

const TESSDATA_ENTRIES = 24;
const TESSDATA_LSTM = 17;
const TESSDATA_LSTM_UNICHARSET = 21;
const TESSDATA_LSTM_RECODER = 22;
const TESSDATA_VERSION = 23;

class ByteWriter {
    private chunks: Uint8Array[] = [];

    u8(value: number) {
        this.chunks.push(new Uint8Array([value & 0xff]));
    }

    i8(value: number) {
        const buf = new ArrayBuffer(1);
        new DataView(buf).setInt8(0, value);
        this.chunks.push(new Uint8Array(buf));
    }

    i32(value: number) {
        const buf = new ArrayBuffer(4);
        new DataView(buf).setInt32(0, value, true);
        this.chunks.push(new Uint8Array(buf));
    }

    u32(value: number) {
        const buf = new ArrayBuffer(4);
        new DataView(buf).setUint32(0, value, true);
        this.chunks.push(new Uint8Array(buf));
    }

    f32(value: number) {
        const buf = new ArrayBuffer(4);
        new DataView(buf).setFloat32(0, value, true);
        this.chunks.push(new Uint8Array(buf));
    }

    f64(value: number) {
        const buf = new ArrayBuffer(8);
        new DataView(buf).setFloat64(0, value, true);
        this.chunks.push(new Uint8Array(buf));
    }

    str(value: string) {
        const encoded = new TextEncoder().encode(value);
        this.u32(encoded.byteLength);
        this.chunks.push(encoded);
    }

    raw(bytes: Uint8Array) {
        this.chunks.push(bytes);
    }

    finish(): Uint8Array {
        const total = this.chunks.reduce((sum, chunk) => sum + chunk.byteLength, 0);
        const out = new Uint8Array(total);
        let offset = 0;
        for (const chunk of this.chunks) {
            out.set(chunk, offset);
            offset += chunk.byteLength;
        }
        return out;
    }
}

interface ISyntheticOptions {
    trainingByte?: number;
    matrixMode?: number;
    emptyValue?: number;
    weights?: number[];
    trailingBytes?: Uint8Array;
}

function writeNetworkHeader(w: ByteWriter, typeName: string, training: number, ni: number, no: number, name: string) {
    w.i8(0); // NT_NONE -> string follows
    w.str(typeName);
    w.i8(training);
    w.i8(0); // needs_to_backprop
    w.i32(128); // NF_ADAM
    w.i32(ni);
    w.i32(no);
    w.i32(0); // num_weights
    w.str(name);
}

function writeF64Matrix(w: ByteWriter, mode: number, dim1: number, dim2: number, emptyValue: number, values: number[]) {
    w.u8(mode);
    w.i32(dim1);
    w.i32(dim2);
    w.f64(emptyValue);
    for (const v of values) {
        w.f64(v);
    }
}

function buildSyntheticTraineddata(options: ISyntheticOptions = {}) {
    const trainingByte = options.trainingByte ?? 2; // TS_TEMP_DISABLE
    const matrixMode = options.matrixMode ?? 132; // kDoubleFlag | kAdamFlag
    const emptyValue = options.emptyValue ?? 0;

    // 5 matrices: 4 LSTM gates (2x5 = 10 weights each) + 1 Softmax FC (3x3 = 9 weights) = 49 weights total.
    const defaultWeights = Array.from({ length: 49 }, (_, i) => (i - 24) * 0.123456789012345 + 1e-7 * (i + 1));
    const weights = options.weights ?? defaultWeights;

    const w = new ByteWriter();
    // Root: Series[Input, LSTM(4 gates), Softmax]
    writeNetworkHeader(w, 'Series', trainingByte, 4, 3, 'Series');
    w.u32(3);

    // Child 0: Input (5 x int32 StaticShape)
    writeNetworkHeader(w, 'Input', trainingByte, 4, 4, 'Input');
    for (const v of [1, 36, 0, 1, 1]) {
        w.i32(v);
    }

    // Child 1: 1D LSTM (ni=4, ns=2 -> na = ni + ns = 6, so not 2D -> 4 gates CI, GI, GF1, GO)
    writeNetworkHeader(w, 'LSTM', trainingByte, 4, 2, 'Lfx2');
    w.i32(6); // na = ni(4) + ns(2)
    let cursor = 0;
    for (let gate = 0; gate < 4; gate += 1) {
        writeF64Matrix(w, matrixMode, 2, 5, gate === 0 ? emptyValue : 0, weights.slice(cursor, cursor + 10));
        cursor += 10;
    }

    // Child 2: Softmax FC (3x3)
    writeNetworkHeader(w, 'Softmax', trainingByte, 2, 3, 'Output');
    writeF64Matrix(w, matrixMode, 3, 3, 0, weights.slice(cursor, cursor + 9));

    // LSTMRecognizer tail: 49-char network_str_ (4 + 49 = 53 B) + 28 scalar B = 81 B total.
    w.str('[1,36,0,1Lfx2O1c3-synthetic-recognizer-tail-pad!]');
    w.i32(0); // training_flags_
    w.i32(100); // training_iteration_
    w.i32(100); // sample_iteration_
    w.i32(0); // null_char_
    w.f32(0.999); // adam_beta_
    w.f32(0.001); // learning_rate_
    w.f32(0.5); // momentum_

    if (options.trailingBytes) {
        w.raw(options.trailingBytes);
    }

    const lstmBytes = w.finish();
    const configBytes = new TextEncoder().encode('tessedit_load_sublangs grc\n');
    const unicharsetBytes = new TextEncoder().encode('3\nNULL 0 Common 0\na 0 Latin 1\nb 0 Latin 2\n');
    const recoderBytes = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]);
    const versionBytes = new TextEncoder().encode('4.00.00alpha:synthetic');

    const components = new Map<number, Uint8Array>([
        [TRAINEDDATA_CONFIG, configBytes],
        [TESSDATA_LSTM, lstmBytes],
        [TESSDATA_LSTM_UNICHARSET, unicharsetBytes],
        [TESSDATA_LSTM_RECODER, recoderBytes],
        [TESSDATA_VERSION, versionBytes],
    ]);

    const headerBytes = 4 + TESSDATA_ENTRIES * 8;
    let totalBytes = headerBytes;
    for (const bytes of components.values()) {
        totalBytes += bytes.byteLength;
    }
    const out = new Uint8Array(totalBytes);
    const view = new DataView(out.buffer);
    view.setInt32(0, TESSDATA_ENTRIES, true);
    let offset = headerBytes;
    for (let i = 0; i < TESSDATA_ENTRIES; i += 1) {
        const comp = components.get(i);
        if (!comp) {
            view.setBigInt64(4 + i * 8, -1n, true);
            continue;
        }
        view.setBigInt64(4 + i * 8, BigInt(offset), true);
        out.set(comp, offset);
        offset += comp.byteLength;
    }

    return {
        bytes: out,
        weights,
        matrixCount: 5,
        configBytes,
        unicharsetBytes,
        recoderBytes,
        versionBytes,
    };
}

describe('convertTraineddataToFloat32', () => {
    it('converts all float64 WeightMatrices to native float32 and preserves all non-weight components and offsets', () => {
        const synthetic = buildSyntheticTraineddata();
        const converted = convertTraineddataToFloat32(synthetic.bytes);

        const expectedDelta = 4 * (synthetic.weights.length + synthetic.matrixCount);
        expect(converted.byteLength).toBe(synthetic.bytes.byteLength - expectedDelta);

        // Non-LSTM components before and after component 17 must be byte-identical with rebuilt offsets.
        expect(readTraineddataComponent(converted, TRAINEDDATA_CONFIG)).toEqual(synthetic.configBytes);
        expect(readTraineddataComponent(converted, TESSDATA_LSTM_UNICHARSET)).toEqual(synthetic.unicharsetBytes);
        expect(readTraineddataComponent(converted, TESSDATA_LSTM_RECODER)).toEqual(synthetic.recoderBytes);
        expect(readTraineddataComponent(converted, TESSDATA_VERSION)).toEqual(synthetic.versionBytes);

        // Verify the converted LSTM component is smaller by exactly expectedDelta and stores Math.fround values.
        const inputLstm = readTraineddataComponent(synthetic.bytes, TESSDATA_LSTM)!;
        const outputLstm = readTraineddataComponent(converted, TESSDATA_LSTM)!;
        expect(outputLstm.byteLength).toBe(inputLstm.byteLength - expectedDelta);

        // Tail (last 81 bytes) must be byte-identical.
        expect(outputLstm.subarray(outputLstm.byteLength - 81)).toEqual(inputLstm.subarray(inputLstm.byteLength - 81));

        // Verify the Softmax FC matrix right before the 81-byte tail: mode=4 (132 & ~128), dim1=3, dim2=3, empty_=0f, 9 float32 weights.
        const fcWeights = synthetic.weights.slice(40, 49);
        const fcStart = outputLstm.byteLength - 81 - (1 + 4 + 4 + 4 + 9 * 4);
        const view = new DataView(outputLstm.buffer, outputLstm.byteOffset, outputLstm.byteLength);
        expect(view.getUint8(fcStart)).toBe(4);
        expect(view.getInt32(fcStart + 1, true)).toBe(3);
        expect(view.getInt32(fcStart + 5, true)).toBe(3);
        expect(view.getFloat32(fcStart + 9, true)).toBe(0);
        for (let i = 0; i < fcWeights.length; i += 1) {
            expect(view.getFloat32(fcStart + 13 + i * 4, true)).toBe(Math.fround(fcWeights[i]!));
        }
    });

    it('refuses a second conversion (already missing kDoubleFlag)', () => {
        const synthetic = buildSyntheticTraineddata();
        const converted = convertTraineddataToFloat32(synthetic.bytes);
        expect(() => convertTraineddataToFloat32(converted)).toThrow(/missing kDoubleFlag/u);
    });

    it('refuses int8 WeightMatrices', () => {
        const synthetic = buildSyntheticTraineddata({ matrixMode: 129 }); // kDoubleFlag | kInt8Flag
        expect(() => convertTraineddataToFloat32(synthetic.bytes)).toThrow(/int8/u);
    });

    it('refuses training-enabled layers (training byte 1)', () => {
        const synthetic = buildSyntheticTraineddata({ trainingByte: 1 });
        expect(() => convertTraineddataToFloat32(synthetic.bytes)).toThrow(/training-enabled/u);
    });

    it('refuses trailing garbage bytes in the LSTM component', () => {
        const synthetic = buildSyntheticTraineddata({ trailingBytes: new Uint8Array([0xde, 0xad]) });
        expect(() => convertTraineddataToFloat32(synthetic.bytes)).toThrow(/unconsumed trailing bytes/u);
    });

    it('refuses nonzero WeightMatrix empty_ values and float32 overflows', () => {
        const nonZeroEmpty = buildSyntheticTraineddata({ emptyValue: 1.5 });
        expect(() => convertTraineddataToFloat32(nonZeroEmpty.bytes)).toThrow(/nonzero empty_/u);

        const overflowWeights = Array.from({ length: 49 }, () => 0.1);
        overflowWeights[3] = 1e300;
        const overflow = buildSyntheticTraineddata({ weights: overflowWeights });
        expect(() => convertTraineddataToFloat32(overflow.bytes)).toThrow(/Float32 overflow/u);
    });
});
