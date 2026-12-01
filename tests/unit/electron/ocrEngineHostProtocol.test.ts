import {describe, expect, it} from 'vitest';
import {
    decodeOcrEngineHostEvent,
    decodeOcrEngineHostRequest,
    type IOcrEngineLaneReply,
    type TOcrEngineHostEvent,
} from '@electron/features/ocr/main/ocrEngineHostProtocol';
import {createOcrPassInitKey} from '@contracts/browserOcrEngine';
import {AVAILABLE_OCR_LANGUAGES} from '@contracts/ocrLanguages';
import {buildTesseractPassArgv, createTesseractPassPlan} from '@ocr-core/tesseractRecipe';

const ENGLISH_PASS = createTesseractPassPlan({outputBase: '/work/out', languages: ['eng'], dpi: 300, outputs: {tsv: true}});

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
            reply: {id: 1, ok: true},
        },
        {
            type: 'reply',
            lane: 0,
            reply: {id: 1, ok: false},
        },
        {
            type: 'reply',
            lane: 0,
            reply: {id: 1, ok: true, result: {passes: []}, wasmMemoryBytes: -1},
        },
        {
            type: 'reply',
            lane: 0,
            reply: {id: 1, ok: true, result: {passes: []}, wasmMemoryBytes: 12.5},
        },
        {
            type: 'reply',
            lane: -1,
            reply: {id: 1, ok: false, error: 'bad lane'},
        },
        {
            type: 'exit',
            lane: 0,
            code: 1.5,
        },
    ])('rejects malformed host event %#', (frame) => {
        expect(decodeOcrEngineHostEvent(frame)).toBeNull();
    });

    it('accepts a pass of sixteen languages whose Greek also mounts Ancient Greek', () => {
        const others = AVAILABLE_OCR_LANGUAGES.map((language) => language.code)
            .filter((code) => code !== 'ell' && code !== 'grc')
            .slice(0, 15);
        const pass = createTesseractPassPlan({outputBase: '/work/out', languages: ['ell', ...others], dpi: 300, outputs: {tsv: true}});
        expect(pass.models).toHaveLength(17);
        expect(pass.models).toContain('grc');
        expect(
            decodeOcrEngineHostRequest({
                type: 'run',
                lane: 0,
                message: {id: 1, request: {image: new Uint8Array([0]), passes: [pass]}},
            })?.type,
        ).toBe('run');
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
                        passes: [createTesseractPassPlan({outputBase: '/work/out', languages, dpi: 300, outputs: {tsv: true}})],
                    },
                },
            })?.type;
        for (const code of codes) {
            expect(decode([code]), code).toBe('run');
        }
        expect(decode(codes)).toBe('run');
    });

    it('decodes valid host requests and rejects invalid image descriptors', () => {
        expect(decodeOcrEngineHostRequest({type: 'shutdown'})).toEqual({type: 'shutdown'});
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
                        passes: [{...ENGLISH_PASS, languages: ['fra'], models: ['fra']}],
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

    it('accepts hOCR down to words or to characters and refuses character boxes without hOCR', () => {
        const decodePasses = (passes: unknown[]) =>
            decodeOcrEngineHostRequest({type: 'run', lane: 0, message: {id: 4, request: {image: new Uint8Array([0]), passes}}})?.type ??
            'rejected';
        const argv = (pass: typeof ENGLISH_PASS) => buildTesseractPassArgv(pass, {bilevel: false}).join(' ');
        // Character boxes are a per-call switch: word hOCR on a TSV pass keeps its warm instance.
        const wordHocr = {...ENGLISH_PASS, runtime: {...ENGLISH_PASS.runtime, outputs: {pdf: false, tsv: true, hocr: true}}};
        expect(decodePasses([wordHocr])).toBe('run');
        expect(argv(wordHocr)).toContain('-c tessedit_create_hocr=1 -c hocr_char_boxes=0');
        // The early-print hOCR pass asks for character boxes, and for alternatives at Init.
        const charHocr = createTesseractPassPlan({outputBase: '/work/out', languages: ['eng'], dpi: 300, outputs: {hocr: true}});
        expect(charHocr.runtime).toMatchObject({outputs: {pdf: false, tsv: false, hocr: true}, hocrCharBoxes: true});
        expect(charHocr.initVariables).toContainEqual(['lstm_choice_mode', '2']);
        expect(decodePasses([charHocr])).toBe('run');
        expect(argv(charHocr)).toContain('-c tessedit_create_hocr=1 -c hocr_char_boxes=1');
        expect(argv(ENGLISH_PASS)).not.toContain('hocr');

        expect(decodePasses([{...ENGLISH_PASS, runtime: {...ENGLISH_PASS.runtime, hocrCharBoxes: true}}])).toBe('rejected');
        expect(decodePasses([{...charHocr, runtime: {...charHocr.runtime, hocrCharBoxes: 1}}])).toBe('rejected');
        const tsvWithCharBoxes = {...charHocr.runtime, outputs: {pdf: false, tsv: true, hocr: false}};
        expect(decodePasses([{...charHocr, runtime: tsvWithCharBoxes}])).toBe('rejected');
        // Nor may Init carry the switch, even under the key it would make.
        const atInit = {...ENGLISH_PASS, initVariables: [['hocr_char_boxes', '1'] as [string, string]]};
        expect(decodePasses([{...atInit, initKey: createOcrPassInitKey(atInit)}])).toBe('rejected');
    });

    it('preserves discriminated union soundness on IOcrEngineLaneReply and TOcrEngineHostEvent', () => {
        const inspectReply = (reply: IOcrEngineLaneReply) => {
            if (reply.ok) {
                // @ts-expect-error error does not exist on ok: true lane reply
                void reply.error;
                return reply.result.passes.length;
            }
            // @ts-expect-error result does not exist on ok: false lane reply
            void reply.result;
            return reply.error.length;
        };

        // @ts-expect-error ok: true reply must include result
        const _missingResult: IOcrEngineLaneReply = {id: 1, ok: true};
        // @ts-expect-error ok: false reply must include error
        const _missingError: IOcrEngineLaneReply = {id: 2, ok: false};
        // @ts-expect-error ok: true reply cannot carry error instead of result
        const _mixedBranch: IOcrEngineLaneReply = {id: 3, ok: true, error: 'wrong'};

        const event: TOcrEngineHostEvent = {
            type: 'reply',
            lane: 0,
            reply: {
                id: 1,
                ok: true,
                result: {passes: []},
            },
        };

        expect(inspectReply(event.reply)).toBe(0);
        expect([_missingResult.id, _missingError.id, _mixedBranch.id]).toEqual([1, 2, 3]);
    });
});
