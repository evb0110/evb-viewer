import { describe, expect, it, vi } from 'vitest';
import type { IOcrWord } from '@contracts/shared';
import type { IPdfViewport } from '@app/types/pdfDocument';
import { cast } from '@tests/helpers/cast';

const { transformOcrWordToViewport } = await import('@app/modules/pdf-viewer/engine/ocr/pdf-word-box-geometry/transformOcrWordToViewport');
const { transformWordBox } = await import('@app/modules/pdf-viewer/engine/ocr/pdf-word-box-geometry/transformWordBox');

describe('transformOcrWordToViewport', () => {
    const baseWord: IOcrWord = {
        text: 'hello',
        x: 100,
        y: 50,
        width: 200,
        height: 30,
    };

    it('maps OCR pixels through the PDF viewport', () => {
        const viewport = cast<IPdfViewport>({ convertToViewportPoint: vi.fn((x: number, y: number) => [x + 10, y + 20]) });

        expect(
            transformOcrWordToViewport(
                baseWord,
                {
                    render: {
                        imagePx: {
                            w: 1000,
                            h: 500,
                        },
                    },
                },
                2000,
                1000,
                viewport,
            ),
        ).toEqual({
            x: 210,
            y: 860,
            width: 400,
            height: 60,
        });
    });

    it('returns null when the viewport returns an invalid rectangle', () => {
        const viewport = cast<IPdfViewport>({
            convertToViewportPoint: vi.fn().mockReturnValueOnce([0, Number.NaN]).mockReturnValueOnce([10, 20]),
        });

        expect(
            transformOcrWordToViewport(
                baseWord,
                {
                    render: {
                        imagePx: {
                            w: 1000,
                            h: 500,
                        },
                    },
                },
                2000,
                1000,
                viewport,
            ),
        ).toBeNull();
    });

    it.each([
        [
            90,
            {
                x: 920,
                y: 100,
                width: 30,
                height: 200,
            },
        ],
    ] as const)('maps the OCR box through the current %d degree viewport', (rotation, expected) => {
        const viewport = cast<IPdfViewport>({
            convertToViewportPoint: vi.fn((x: number, y: number) => {
                if (rotation === 90) {
                    return [y, x];
                }
                return [1000 - y, 1000 - x];
            }),
        });

        expect(
            transformOcrWordToViewport(
                baseWord,
                {
                    render: {
                        imagePx: {
                            w: 1000,
                            h: 1000,
                        },
                    },
                },
                1000,
                1000,
                viewport,
            ),
        ).toEqual(expected);
    });

    it('maps the 100 by 200 audit case through a 180 degree viewport', () => {
        const viewport = cast<IPdfViewport>({
            viewBox: [0, 0, 100, 200],
            convertToViewportPoint: vi.fn((x: number, y: number) => [100 - x, y]),
        });

        expect(
            transformOcrWordToViewport(
                {
                    text: 'audit',
                    x: 10,
                    y: 20,
                    width: 30,
                    height: 10,
                },
                {
                    render: {
                        imagePx: {
                            w: 100,
                            h: 200,
                        },
                    },
                },
                100,
                200,
                viewport,
            ),
        ).toEqual({
            x: 60,
            y: 170,
            width: 30,
            height: 10,
        });
    });
});

describe('transformWordBox', () => {
    const baseWord: IOcrWord = {
        text: 'hello',
        x: 100,
        y: 50,
        width: 200,
        height: 30,
    };

    it('scales word box proportionally when scales are equal', () => {
        const result = transformWordBox(baseWord, 1000, 500, 2000, 1000);

        expect(result.x).toBe(200);
        expect(result.y).toBe(100);
        expect(result.width).toBe(400);
        expect(result.height).toBe(60);
        expect(result.isCurrent).toBe(false);
    });

    it('uses per-axis scaling when rendered dimensions are not proportional', () => {
        const result = transformWordBox(baseWord, 1000, 500, 2000, 900);

        expect(result.x).toBeCloseTo(baseWord.x * 2);
        expect(result.y).toBeCloseTo(baseWord.y * 1.8);
        expect(result.width).toBeCloseTo(baseWord.width * 2);
        expect(result.height).toBeCloseTo(baseWord.height * 1.8);
    });

    it('fails loudly for rotated OCR artifacts because this legacy transform is rotation-blind', () => {
        vi.spyOn(console, 'error').mockImplementation(() => undefined);
        expect(() => transformWordBox(baseWord, 1000, 500, 2000, 1000, 90)).toThrow('transformOcrWordToViewport');
    });

    it('returns zero-size box when image dimensions are missing', () => {
        const result = transformWordBox(baseWord, undefined, undefined, 800, 600);

        expect(result).toEqual({
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            isCurrent: false,
        });
    });
});
