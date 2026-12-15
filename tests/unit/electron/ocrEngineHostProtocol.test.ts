import { describe, expect, it } from 'vitest';
import { decodeOcrEngineHostEvent, decodeOcrEngineHostRequest } from '@electron/features/ocr/main/ocrEngineHostProtocol';
import { createOcrPassInitKey } from '@contracts/browserOcrEngine';
import { AVAILABLE_OCR_LANGUAGES } from '@contracts/ocrLanguages';
import { buildTesseractPassArgv, createTesseractPassPlan } from '@ocr-core/tesseractRecipe';

const ENGLISH_PASS = createTesseractPassPlan({ outputBase: '/work/out', languages: ['eng'], dpi: 300 });

describe('ocrEngineHostProtocol', () => {
    it('decodes success and error lane replies as a discriminated union', () => {
        const outputBytes = new Uint8Array([10, 20]);
        const successEvent = decodeOcrEngineHostEvent({
            type: 'reply',
            lane: 0,
            reply: {
                id: 1,
                ok: true,
                result: {
                    passes: [
                        {
                            stderr: '',
                            outputs: [outputBytes],
                        },
                    ],
                },
                wasmMemoryBytes: 256 * 1024 * 1024,
            },
        });
        expect(successEvent).not.toBeNull();
        expect(successEvent?.type).toBe('reply');
        if (successEvent?.type === 'reply') {
            expect(successEvent.reply.ok).toBe(true);
            if (successEvent.reply.ok) {
                expect(successEvent.reply.result.passes).toHaveLength(1);
                expect(successEvent.reply.result.passes[0]?.outputs[0]).toEqual(outputBytes);
                expect(successEvent.reply.wasmMemoryBytes).toBe(256 * 1024 * 1024);
            }
        }

        const failureEvent = decodeOcrEngineHostEvent({
            type: 'reply',
            lane: 1,
            reply: {
                id: 2,
                ok: false,
                error: 'tesseract failed',
                wasmMemoryBytes: 0,
            },
        });
        expect(failureEvent).toEqual({
            type: 'reply',
            lane: 1,
            reply: {
                id: 2,
                ok: false,
                error: 'tesseract failed',
                wasmMemoryBytes: 0,
            },
        });
    });

    it.each([
        {
            type: 'reply',
            lane: 0,
            reply: { id: 1, ok: true },
        },
        {
            type: 'reply',
            lane: 0,
            reply: { id: 1, ok: false },
        },
        {
            type: 'reply',
            lane: 0,
            reply: { id: 1, ok: true, result: { passes: [] }, wasmMemoryBytes: -1 },
        },
        {
            type: 'reply',
            lane: 0,
            reply: { id: 1, ok: true, result: { passes: [] }, wasmMemoryBytes: 12.5 },
        },
        {
            type: 'reply',
            lane: -1,
            reply: { id: 1, ok: false, error: 'bad lane' },
        },
        {
            type: 'exit',
            lane: 0,
            code: 1.5,
        },
    ])('rejects malformed host event %#', (frame) => {
        expect(decodeOcrEngineHostEvent(frame)).toBeNull();
    });

    it('accepts a pass for each registry language and one for all of them', () => {
        const codes = AVAILABLE_OCR_LANGUAGES.map((language) => language.code);
        expect(codes).toEqual(expect.arrayContaining(['kat', 'lit', 'lav', 'isl', 'sqi']));
        const decode = (languages: string[]) =>
            decodeOcrEngineHostRequest({
                type: 'run',
                lane: 0,
                message: {
                    id: 1,
                    request: {
                        image: new Uint8Array([0]),
                        passes: [createTesseractPassPlan({ outputBase: '/work/out', languages, dpi: 300 })],
                    },
                },
            })?.type;
        for (const code of codes) {
            expect(decode([code]), code).toBe('run');
        }
        expect(decode(codes)).toBe('run');
    });

    it('decodes valid host requests and rejects invalid image descriptors', () => {
        expect(decodeOcrEngineHostRequest({ type: 'shutdown' })).toEqual({ type: 'shutdown' });
        expect(
            decodeOcrEngineHostRequest({
                type: 'run',
                lane: 0,
                message: {
                    id: 3,
                    request: {
                        image: {
                            kind: 'file',
                            path: '/tmp/page.ppm',
                            width: 100,
                            height: 200,
                        },
                        passes: [ENGLISH_PASS],
                    },
                },
            })?.type,
        ).toBe('run');
        // A pass whose key does not name its Init values could share another recipe's warm instance.
        expect(
            decodeOcrEngineHostRequest({
                type: 'run',
                lane: 0,
                message: {
                    id: 3,
                    request: {
                        image: new Uint8Array([0]),
                        passes: [{ ...ENGLISH_PASS, languages: ['fra'], models: ['fra'] }],
                    },
                },
            }),
        ).toBeNull();
        expect(
            decodeOcrEngineHostRequest({
                type: 'run',
                lane: 0,
                message: {
                    id: 3,
                    request: {
                        image: {
                            kind: 'file',
                            path: '',
                            width: 0,
                            height: 200,
                        },
                    },
                },
            }),
        ).toBeNull();
    });

    it('runs every pass as hOCR, down to words or to characters, and refuses other outputs', () => {
        const decodePasses = (passes: unknown[]) =>
            decodeOcrEngineHostRequest({ type: 'run', lane: 0, message: { id: 4, request: { image: new Uint8Array([0]), passes } } })
                ?.type ?? 'rejected';
        const argv = (pass: typeof ENGLISH_PASS) => buildTesseractPassArgv(pass, { bilevel: false }).join(' ');
        expect(decodePasses([ENGLISH_PASS])).toBe('run');
        expect(argv(ENGLISH_PASS)).toContain('-c tessedit_create_hocr=1 -c hocr_char_boxes=0');
        expect(argv(ENGLISH_PASS)).not.toMatch(/tessedit_create_(pdf|tsv)|textonly_pdf/u);
        // Character boxes are a per-call switch: they keep the warm instance.
        const boxes = { ...ENGLISH_PASS, runtime: { ...ENGLISH_PASS.runtime, hocrCharBoxes: true } };
        expect(decodePasses([boxes])).toBe('run');
        expect(argv(boxes)).toContain('-c tessedit_create_hocr=1 -c hocr_char_boxes=1');
        // The early-print passes ask for character boxes, and for alternatives at Init.
        const characters = createTesseractPassPlan({ outputBase: '/work/out', languages: ['eng'], dpi: 300, characters: true });
        expect(characters.runtime.hocrCharBoxes).toBe(true);
        expect(characters.initVariables).toContainEqual(['lstm_choice_mode', '2']);
        expect(decodePasses([characters])).toBe('run');

        expect(decodePasses([{ ...characters, runtime: { ...characters.runtime, hocrCharBoxes: 1 } }])).toBe('rejected');
        const { hocrCharBoxes: _omitted, ...withoutSwitch } = ENGLISH_PASS.runtime;
        expect(decodePasses([{ ...ENGLISH_PASS, runtime: withoutSwitch }])).toBe('rejected');
        // A pass that asks for Tesseract's PDF or TSV is not one the engine runs.
        expect(
            decodePasses([{ ...ENGLISH_PASS, runtime: { ...ENGLISH_PASS.runtime, outputs: { pdf: true, tsv: true, hocr: false } } }]),
        ).toBe('rejected');
        // Nor may Init carry the switch, even under the key it would make.
        const atInit = { ...ENGLISH_PASS, initVariables: [['hocr_char_boxes', '1'] as [string, string]] };
        expect(decodePasses([{ ...atInit, initKey: createOcrPassInitKey(atInit) }])).toBe('rejected');
        const pdfAtInit = { ...ENGLISH_PASS, initVariables: [['tessedit_create_pdf', '1'] as [string, string]] };
        expect(decodePasses([{ ...pdfAtInit, initKey: createOcrPassInitKey(pdfAtInit) }])).toBe('rejected');
        const threadsAtInit = { ...ENGLISH_PASS, initVariables: [['evb_num_threads', '4'] as [string, string]] };
        expect(decodePasses([{ ...threadsAtInit, initKey: createOcrPassInitKey(threadsAtInit) }])).toBe('rejected');
    });

    it('validates lane maxThreads and per-request threads and emits evb_num_threads only when > 1', () => {
        expect(
            decodeOcrEngineHostRequest({
                type: 'start',
                lane: 0,
                workerPath: '/tmp/ocr-engine-worker.js',
                workerData: { engineDir: '/tmp/wasm', tessdataDir: '/tmp/tessdata', maxThreads: 4 },
            }),
        ).toEqual({
            type: 'start',
            lane: 0,
            workerPath: '/tmp/ocr-engine-worker.js',
            workerData: { engineDir: '/tmp/wasm', tessdataDir: '/tmp/tessdata', maxThreads: 4 },
        });
        expect(
            decodeOcrEngineHostRequest({
                type: 'start',
                lane: 0,
                workerPath: '/tmp/ocr-engine-worker.js',
                workerData: { engineDir: '/tmp/wasm', tessdataDir: '/tmp/tessdata', maxThreads: 0 },
            }),
        ).toBeNull();
        expect(
            decodeOcrEngineHostRequest({
                type: 'run',
                lane: 0,
                message: {
                    id: 5,
                    request: { image: new Uint8Array([0]), passes: [ENGLISH_PASS], threads: 4 },
                },
            })?.type,
        ).toBe('run');
        expect(
            decodeOcrEngineHostRequest({
                type: 'run',
                lane: 0,
                message: {
                    id: 6,
                    request: { image: new Uint8Array([0]), passes: [ENGLISH_PASS], threads: 17 },
                },
            }),
        ).toBeNull();

        expect(buildTesseractPassArgv(ENGLISH_PASS, { bilevel: false, threads: 1 })).not.toContain('evb_num_threads=1');
        expect(buildTesseractPassArgv(ENGLISH_PASS, { bilevel: false, threads: 4 }).join(' ')).toContain('-c evb_num_threads=4');
    });
});
