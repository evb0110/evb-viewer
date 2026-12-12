import * as v from 'valibot';
import { BROWSER_QPDF_ENGINE_WASM_SHA256 } from '@contracts/browserQpdfEngine';

/**
 * `replay.v1.json`: a local receipt that names a registered synthetic
 * reproducer and the exact engine artifacts it runs on.
 *
 * It carries enums, digests and capped integers only: no command line,
 * path, file name, URL, credential, selector, text, document digest or byte
 * array. `operation` is the discriminant; each future operation is a new
 * variant with its own bounds and its own recipe. The receipt describes a
 * synthetic reproducer, never a claim that a field failure maps to it.
 */

export const REPLAY_RECEIPT_FILE_NAME = 'replay.v1.json';
export const REPLAY_RECEIPT_SCHEMA_VERSION = 1;
/** Far above any valid receipt, so a parser never reads an unbounded file. */
export const REPLAY_RECEIPT_MAX_JSON_CHARS = 4_096;

/** Pinned SHA-256 of `evb-qpdf.mjs`, the glue the desktop engine imports (see `scripts/wasm-artifacts.mjs`). */
export const QPDF_ENGINE_GLUE_SHA256 = '588c8d50aba83da884a48dbcfb15cd74589403f2086f94ea3d8da5f1d2eb530d';

export const REPLAY_FIXTURE_IDS = ['bad-pdf-header-only-v1'] as const;
export type TReplayFixtureId = (typeof REPLAY_FIXTURE_IDS)[number];

const sha256Schema = v.pipe(v.string(), v.regex(/^[0-9a-f]{64}$/u));

const qpdfRewriteReceiptSchema = v.strictObject({
    schemaVersion: v.literal(REPLAY_RECEIPT_SCHEMA_VERSION),
    operation: v.literal('qpdf-rewrite'),
    // Canonical order and cardinality: exactly one engine and one glue, no models.
    artifacts: v.strictObject({
        wasm: v.strictTuple([v.strictObject({ id: v.literal('qpdf-wasm'), sha256: sha256Schema })]),
        glue: v.strictTuple([v.strictObject({ id: v.literal('qpdf-glue'), sha256: sha256Schema })]),
        models: v.strictTuple([]),
    }),
    host: v.strictObject({
        mode: v.literal('desktop-node-wasm'),
        threads: v.literal(1),
    }),
    options: v.strictObject({
        profile: v.literal('rewrite-defaults'),
    }),
    inputs: v.strictTuple([
        v.strictObject({
            slot: v.literal('source'),
            fixture: v.literal('bad-pdf-header-only-v1'),
        }),
    ]),
    expect: v.strictObject({
        exitCode: v.literal(2),
        output: v.literal('absent'),
        scratch: v.literal('clean'),
    }),
});

const replayReceiptSchema = v.variant('operation', [qpdfRewriteReceiptSchema]);

export type IQpdfRewriteReplayReceipt = v.InferOutput<typeof qpdfRewriteReceiptSchema>;
export type TReplayReceipt = v.InferOutput<typeof replayReceiptSchema>;

/** The registered artifacts a `qpdf-rewrite` receipt may name: the trusted release pins. */
export const QPDF_REWRITE_REPLAY_PINS = {
    wasm: BROWSER_QPDF_ENGINE_WASM_SHA256,
    glue: QPDF_ENGINE_GLUE_SHA256,
} as const;

/** Whether a value is a plain JSON object or array all the way down, so no accessor or prototype can answer a read. */
function isPlainJson(value: unknown, depth = 0): boolean {
    if (value === null || typeof value === 'string' || typeof value === 'boolean') {
        return true;
    }
    if (typeof value === 'number') {
        return Number.isFinite(value);
    }
    if (typeof value !== 'object' || depth > 8) {
        return false;
    }
    const prototype = Object.getPrototypeOf(value) as unknown;
    if (Array.isArray(value) ? prototype !== Array.prototype : prototype !== Object.prototype && prototype !== null) {
        return false;
    }
    for (const key of Reflect.ownKeys(value)) {
        const descriptor = Object.getOwnPropertyDescriptor(value, key)!;
        if (Array.isArray(value) && key === 'length') {
            continue;
        }
        if (typeof key !== 'string' || !('value' in descriptor) || !descriptor.enumerable || !isPlainJson(descriptor.value, depth + 1)) {
            return false;
        }
    }
    return true;
}

/** A receipt, or null when the value is not exactly a known variant. */
export function parseReplayReceipt(value: unknown): TReplayReceipt | null {
    if (!isPlainJson(value)) {
        return null;
    }
    const result = v.safeParse(replayReceiptSchema, value);
    return result.success ? result.output : null;
}

/** Parses receipt text with its size bound, or null. */
export function parseReplayReceiptJson(text: string): TReplayReceipt | null {
    if (text.length === 0 || text.length > REPLAY_RECEIPT_MAX_JSON_CHARS) {
        return null;
    }
    try {
        return parseReplayReceipt(JSON.parse(text));
    } catch {
        return null;
    }
}

/** What the engine admission and the loaded artifacts actually were. */
export interface IQpdfReplayObservation {
    wasmSha256: string | null;
    glueSha256: string | null;
    mode: string;
    threads: number;
}

/**
 * The `qpdf-rewrite` receipt for what was observed, or null when a digest is
 * missing, the artifacts are not the registered release, or the admission
 * does not match the recipe's host.
 */
export function buildQpdfRewriteReplayReceipt(observation: IQpdfReplayObservation): IQpdfRewriteReplayReceipt | null {
    const { wasmSha256, glueSha256, mode, threads } = observation;
    if (wasmSha256 !== QPDF_REWRITE_REPLAY_PINS.wasm || glueSha256 !== QPDF_REWRITE_REPLAY_PINS.glue) {
        return null;
    }
    const receipt = parseReplayReceipt({
        schemaVersion: REPLAY_RECEIPT_SCHEMA_VERSION,
        operation: 'qpdf-rewrite',
        artifacts: {
            wasm: [{ id: 'qpdf-wasm', sha256: wasmSha256 }],
            glue: [{ id: 'qpdf-glue', sha256: glueSha256 }],
            models: [],
        },
        host: { mode, threads },
        options: { profile: 'rewrite-defaults' },
        inputs: [{ slot: 'source', fixture: 'bad-pdf-header-only-v1' }],
        expect: { exitCode: 2, output: 'absent', scratch: 'clean' },
    });
    return receipt?.operation === 'qpdf-rewrite' ? receipt : null;
}
