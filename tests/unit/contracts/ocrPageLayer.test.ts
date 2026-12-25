import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { decodeOcrStructuredPageLayer, encodeOcrStructuredPageLayer, ocrAffineFromMatrix } from '@contracts/ocrStructuredPageLayer';

const FIXTURE = readFileSync(join(process.cwd(), 'native/protocol-fixtures/pdf-page-ops-ocr-structured-layer.json'), 'utf8');

/** An edit of the fixture that `pdf-page-ops-ocr-structured-layer-cases.json` describes, read by both test suites. */
interface ISharedLayerCase {
    label: string;
    path?: (string | number)[];
    value?: unknown;
    valueSource?: string;
    valueHex?: string;
    omit?: true;
    repeat?: number;
    prefixHex?: string;
}

const SHARED_CASES = JSON.parse(
    readFileSync(join(process.cwd(), 'native/protocol-fixtures/pdf-page-ops-ocr-structured-layer-cases.json'), 'utf8'),
) as Record<'refused' | 'accepted', ISharedLayerCase[]>;

function hexBytes(hex: string) {
    return Uint8Array.from(hex.match(/../gu)!, (pair) => Number.parseInt(pair, 16));
}

/** The fixture with the case's edit, as bytes. */
function sharedCaseBytes(sharedCase: ISharedLayerCase) {
    const marker = JSON.stringify('__EVB_SHARED_CASE_EDIT__');
    const encoder = new TextEncoder();
    const layer = JSON.parse(FIXTURE) as Record<string, unknown>;
    let edit: Uint8Array | undefined;
    if (sharedCase.path) {
        const key = sharedCase.path.at(-1)!;
        const parent = sharedCase.path.slice(0, -1).reduce<Record<string | number, unknown>>((value, step) => {
            const next = value[step];
            if (typeof next !== 'object' || next === null) {
                throw new Error(`Expected container at ${String(step)}`);
            }
            return next as Record<string | number, unknown>;
        }, layer);
        if (sharedCase.omit) {
            Reflect.deleteProperty(parent, key);
        } else if (sharedCase.repeat !== undefined) {
            const current = parent[key];
            if (!Array.isArray(current)) {
                throw new Error(`Expected array at ${String(key)}`);
            }
            parent[key] = Array.from({ length: sharedCase.repeat }, () => current[0]);
        } else {
            edit =
                sharedCase.valueSource !== undefined
                    ? encoder.encode(sharedCase.valueSource)
                    : sharedCase.valueHex !== undefined
                      ? hexBytes(sharedCase.valueHex)
                      : encoder.encode(JSON.stringify(sharedCase.value));
            parent[key] = JSON.parse(marker);
        }
    }
    const [before, after] = JSON.stringify(layer).split(marker) as [string, string?];
    return new Uint8Array([
        ...(sharedCase.prefixHex === undefined ? [] : hexBytes(sharedCase.prefixHex)),
        ...encoder.encode(before),
        ...(edit && after !== undefined ? [...edit, ...encoder.encode(after)] : []),
    ]);
}

describe('the structured page layer contract', () => {
    it('reads the fixture the Rust writer reads, and round-trips its bytes', () => {
        const layer = decodeOcrStructuredPageLayer(new TextEncoder().encode(FIXTURE));
        expect(layer).toEqual(JSON.parse(FIXTURE));
        expect(decodeOcrStructuredPageLayer(encodeOcrStructuredPageLayer(layer!))).toEqual(layer);
    });

    it.each(SHARED_CASES.refused.map((sharedCase) => [sharedCase.label, sharedCase] as const))(
        'refuses %s, as the writer does',
        (_label, sharedCase) => {
            expect(decodeOcrStructuredPageLayer(sharedCaseBytes(sharedCase))).toBeNull();
        },
    );

    it.each(SHARED_CASES.accepted.map((sharedCase) => [sharedCase.label, sharedCase] as const))(
        'accepts %s, as the writer does',
        (_label, sharedCase) => {
            expect(decodeOcrStructuredPageLayer(sharedCaseBytes(sharedCase))).not.toBeNull();
        },
    );

    it('turns an affine 3 x 3 matrix into the layer six numbers', () => {
        expect(
            ocrAffineFromMatrix([
                [0.9994, -0.0349, 61.5],
                [0.0349, 0.9994, -42.25],
                [0, 0, 1],
            ]),
        ).toEqual([0.9994, 0.0349, -0.0349, 0.9994, 61.5, -42.25]);
    });
});
