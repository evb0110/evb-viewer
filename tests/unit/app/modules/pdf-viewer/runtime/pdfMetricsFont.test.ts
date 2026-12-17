// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    buildMetricsTrueTypeFont,
    ensurePdfMetricsFont,
    measureMetricsFontTextWidth,
    resolveMetricsFontBaselineRatio,
} from '@app/modules/pdf-viewer/runtime/rendering/pdfMetricsFont';
import { createPdfTextLayer } from '@app/modules/pdf-viewer/runtime/rendering/createPdfTextLayer';
import { createPdfPageViewport } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageViewport';
import type { IPdfTextContent } from '@app/types/pdfDocument';

function computeSfntChecksum(bytes: Uint8Array): number {
    let sum = 0;
    for (let i = 0; i < bytes.length; i += 4) {
        const b0 = bytes[i] ?? 0;
        const b1 = bytes[i + 1] ?? 0;
        const b2 = bytes[i + 2] ?? 0;
        const b3 = bytes[i + 3] ?? 0;
        sum = (sum + (((b0 << 24) | (b1 << 16) | (b2 << 8) | b3) >>> 0)) >>> 0;
    }
    return sum;
}

describe('pdfMetricsFont', () => {
    const originalFontsDescriptor = Object.getOwnPropertyDescriptor(document, 'fonts');

    afterEach(() => {
        document.body.replaceChildren();
        if (originalFontsDescriptor) {
            Object.defineProperty(document, 'fonts', originalFontsDescriptor);
        } else {
            Reflect.deleteProperty(document, 'fonts');
        }
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('builds a spec-valid TrueType binary with exact checksums, hmtx advances, and BMP+astral cmap', () => {
        const built = buildMetricsTrueTypeFont({
            familyName: 'evb-pdf-m-test',
            ascent: 0.7,
            descent: -0.232,
            charWidths: {
                А: 669,
                н: 551,
                е: 468,
                ч: 513,
                ε: 466,
                '𝑥': 572, // U+1D465 astral math italic x -> triggers format 12
            },
        });
        expect(built).not.toBeNull();
        const { bytes, ascender, descender, spaceAdvance, charWidths } = built!;
        expect(ascender).toBe(700);
        expect(descender).toBe(-232);
        expect(spaceAdvance).toBe(250);
        expect(charWidths.get('н'.codePointAt(0)!)).toBe(551);
        expect(charWidths.get('𝑥'.codePointAt(0)!)).toBe(572);

        // SFNT header + whole-font checkSumAdjustment invariant (sum must equal 0xB1B0AFBA).
        const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        expect(view.getUint32(0, false)).toBe(0x00010000);
        const numTables = view.getUint16(4, false);
        expect(numTables).toBe(10);
        expect(computeSfntChecksum(bytes)).toBe(0xb1b0afba);

        // Table directory tags must be in ascending ASCII order and include cmap format 12.
        const tags: string[] = [];
        let cmapOffset = 0;
        for (let i = 0; i < numTables; i += 1) {
            const off = 12 + i * 16;
            const tag = String.fromCharCode(bytes[off]!, bytes[off + 1]!, bytes[off + 2]!, bytes[off + 3]!);
            tags.push(tag);
            if (tag === 'cmap') {
                cmapOffset = view.getUint32(off + 8, false);
            }
        }
        expect(tags).toEqual([...tags].sort());
        expect(view.getUint16(cmapOffset + 2, false)).toBe(2); // Format 4 + Format 12
    });

    it('computes exact baseline ratio and text advance width including word-spacing delta', () => {
        expect(resolveMetricsFontBaselineRatio(800, -200)).toBeCloseTo(0.8, 6);
        expect(resolveMetricsFontBaselineRatio(700, -232)).toBeCloseTo(0.734, 6);

        const font = {
            familyName: 'evb-m-1',
            ascender: 700,
            descender: -232,
            spaceAdvance: 250,
            charWidths: new Map<number, number>([
                [0x20, 250],
                ['A'.codePointAt(0)!, 600],
                ['B'.codePointAt(0)!, 500],
            ]),
            release: () => {},
        };
        // "A B" at 10px with +1px word-spacing delta -> (600 + 250 + 500)/1000 * 10 + 1 = 14.5
        expect(measureMetricsFontTextWidth(font, 'A B', 10, 1)).toBeCloseTo(14.5, 6);
        // Unmapped character returns null so caller falls back cleanly.
        expect(measureMetricsFontTextWidth(font, 'A C', 10, 0)).toBeNull();
    });

    it('applies metrics-only FontFace, exact --word-spacing, and --scale-x in createPdfTextLayer', async () => {
        const addedFaces: unknown[] = [];
        class FakeFontFace {
            readonly family: string;
            readonly source: BufferSource;
            constructor(family: string, source: BufferSource) {
                this.family = family;
                this.source = source;
            }
            load() {
                return Promise.resolve(this);
            }
        }
        vi.stubGlobal('FontFace', FakeFontFace);
        Object.defineProperty(document, 'fonts', {
            configurable: true,
            value: {
                add(face: unknown) {
                    addedFaces.push(face);
                },
                delete() {
                    return true;
                },
            },
        });

        const container = document.createElement('div');
        container.className = 'text-layer textLayer';
        document.body.append(container);

        const textContent: IPdfTextContent = {
            lang: 'ru',
            styles: {
                f6: {
                    fontFamily: 'serif',
                    ascent: 0.7,
                    descent: -0.232,
                    vertical: false,
                    charWidths: {
                        ' ': 250,
                        В: 669,
                        с: 467,
                        и: 551,
                        л: 537,
                        у: 529,
                    },
                },
            },
            items: [
                {
                    str: 'В силу',
                    dir: 'ltr',
                    transform: [10, 0, 0, 10, 100, 700],
                    // Exact width with 350/1000 space (3.5pt): (669 + 350 + 467 + 551 + 537 + 529) / 1000 * 10 = 31.03
                    width: 31.03,
                    height: 10,
                    fontName: 'f6',
                    hasEOL: false,
                    spaceWidth: 3.5,
                },
                // Small math gap space (<= 1.5 * fontHeight) should match its target width.
                {
                    str: ' ',
                    dir: 'ltr',
                    transform: [10, 0, 0, 10, 131.03, 700],
                    width: 2.0,
                    height: 10,
                    fontName: 'f6',
                    hasEOL: false,
                },
                // Wide column gutter (> 1.5 * fontHeight) must NOT be stretched.
                {
                    str: ' ',
                    dir: 'ltr',
                    transform: [10, 0, 0, 10, 140, 700],
                    width: 120,
                    height: 10,
                    fontName: 'f6',
                    hasEOL: false,
                },
            ],
        };

        const layer = createPdfTextLayer({
            textContentSource: textContent,
            container,
            viewport: createPdfPageViewport({ viewBox: [0, 0, 600, 800], scale: 1, rotation: 0 }),
        });
        await layer.render();

        expect(addedFaces.length).toBeGreaterThanOrEqual(1);
        const [phraseSpan, mathSpaceSpan, gutterSpaceSpan] = layer.textDivs;
        expect(phraseSpan!.style.fontFamily).toMatch(/^(?:"evb-pdf-m-\d+"|evb-pdf-m-\d+), serif$/u);
        // spaceWidth=3.5, fontSpace=2.5 -> --word-spacing = 1px
        expect(phraseSpan!.style.getPropertyValue('--word-spacing')).toBe('1px');
        // Exact match -> scaleX == 1 (omitted)
        expect(phraseSpan!.style.getPropertyValue('--scale-x')).toBe('');
        // Math gap space: fontSpace=2.5, target=2.0 -> scaleX = 0.8
        expect(mathSpaceSpan!.style.getPropertyValue('--scale-x')).toBe('0.8');
        // Gutter space: untouched
        expect(gutterSpaceSpan!.style.getPropertyValue('--scale-x')).toBe('');
        layer.cancel();
    });

    it('falls back to cmap format 12 when separated BMP segments exceed the 16-bit format-4 length limit', () => {
        const charWidths: Record<string, number> = {};
        for (let i = 0; i < 8192; i += 1) {
            charWidths[String.fromCodePoint(0x0100 + 2 * i)] = 500;
        }
        const built = buildMetricsTrueTypeFont({
            familyName: 'evb-pdf-m-large-bmp',
            ascent: 0.75,
            descent: -0.25,
            charWidths,
        });
        expect(built).not.toBeNull();
        const { bytes } = built!;
        const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        expect(computeSfntChecksum(bytes)).toBe(0xb1b0afba);

        const numTables = view.getUint16(4, false);
        let cmapOffset = 0;
        for (let i = 0; i < numTables; i += 1) {
            const off = 12 + i * 16;
            const tag = String.fromCharCode(bytes[off]!, bytes[off + 1]!, bytes[off + 2]!, bytes[off + 3]!);
            if (tag === 'cmap') {
                cmapOffset = view.getUint32(off + 8, false);
                break;
            }
        }
        // Only Format 12 (Platform 3, Encoding 10) should be written; Format 4 is omitted.
        expect(view.getUint16(cmapOffset + 2, false)).toBe(1);
        expect(view.getUint16(cmapOffset + 4, false)).toBe(3);
        expect(view.getUint16(cmapOffset + 6, false)).toBe(10);
        const subtableOffset = cmapOffset + view.getUint32(cmapOffset + 8, false);
        expect(view.getUint16(subtableOffset, false)).toBe(12);
    });

    it('keeps active metrics FontFaces registered past the 128-entry cache cap until released', async () => {
        const registeredFaces = new Set<unknown>();
        class FakeFontFace {
            readonly family: string;
            constructor(family: string, _source: BufferSource) {
                this.family = family;
            }
            load() {
                return Promise.resolve(this);
            }
        }
        vi.stubGlobal('FontFace', FakeFontFace);
        Object.defineProperty(document, 'fonts', {
            configurable: true,
            value: {
                add(face: unknown) {
                    registeredFaces.add(face);
                },
                delete(face: unknown) {
                    return registeredFaces.delete(face);
                },
            },
        });

        // Hold an active lease on the first font, then load 135 distinct idle signatures.
        const active = await ensurePdfMetricsFont(document, {
            ascent: 0.75,
            descent: -0.25,
            charWidths: { A: 601 },
        });
        expect(active).not.toBeNull();
        const firstFace = Array.from(registeredFaces).find((face) => (face as { family: string }).family === active!.familyName);
        expect(firstFace).toBeDefined();

        for (let i = 0; i < 135; i += 1) {
            const loaded = await ensurePdfMetricsFont(document, {
                ascent: 0.75,
                descent: -0.25,
                charWidths: { B: 400 + i },
            });
            expect(loaded).not.toBeNull();
            loaded!.release();
        }
        // The actively leased face must still be registered in document.fonts.
        expect(registeredFaces.has(firstFace)).toBe(true);
        // Idle entries beyond the 128 cache limit were evicted.
        expect(registeredFaces.size).toBeLessThanOrEqual(129);

        // Once released, further pressure can evict it cleanly.
        active!.release();
        for (let i = 0; i < 135; i += 1) {
            const loaded = await ensurePdfMetricsFont(document, {
                ascent: 0.75,
                descent: -0.25,
                charWidths: { C: 400 + i },
            });
            loaded?.release();
        }
        expect(registeredFaces.has(firstFace)).toBe(false);
    });

    it('converts spaceWidth into the unscaled font domain under horizontal scaling (Tz)', async () => {
        class FakeFontFace {
            readonly family: string;
            constructor(family: string, _source: BufferSource) {
                this.family = family;
            }
            load() {
                return Promise.resolve(this);
            }
        }
        vi.stubGlobal('FontFace', FakeFontFace);
        Object.defineProperty(document, 'fonts', {
            configurable: true,
            value: {
                add() {},
                delete() {
                    return true;
                },
            },
        });

        const container = document.createElement('div');
        container.className = 'text-layer textLayer';
        document.body.append(container);

        // 10pt glyphs (advance 600), 200 Tz (transform [20, 0, 0, 10, ...]),
        // 250/1000 space => 5pt scaled spaces => total width = 3*(6*2) + 2*5 = 46pt.
        const textContent: IPdfTextContent = {
            lang: 'en',
            styles: {
                f_tz: {
                    fontFamily: 'serif',
                    ascent: 0.75,
                    descent: -0.25,
                    vertical: false,
                    charWidths: { ' ': 250, A: 600, B: 600, C: 600 },
                },
            },
            items: [
                {
                    str: 'A B C',
                    dir: 'ltr',
                    transform: [20, 0, 0, 10, 72, 700],
                    width: 46,
                    height: 10,
                    fontName: 'f_tz',
                    hasEOL: false,
                    spaceWidth: 5,
                },
            ],
        };

        const layer = createPdfTextLayer({
            textContentSource: textContent,
            container,
            viewport: createPdfPageViewport({ viewBox: [0, 0, 600, 800], scale: 1, rotation: 0 }),
        });
        await layer.render();

        const [span] = layer.textDivs;
        // spaceWidth/txScaleX = 5/2 = 2.5 matches font spaceAdvance 2.5 -> no extra word-spacing.
        expect(span!.style.getPropertyValue('--word-spacing')).toBe('');
        // Total unscaled advance = 6+2.5+6+2.5+6 = 23 -> scaleX = 46/23 = 2.
        expect(Number(span!.style.getPropertyValue('--scale-x'))).toBeCloseTo(2, 4);
        layer.cancel();
    });
});
