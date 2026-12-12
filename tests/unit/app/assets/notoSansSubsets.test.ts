import { readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { describe, expect, it } from 'vitest';

const REPO_ROOT = path.resolve(import.meta.dirname, '../../../..');
const MAIN_CSS_PATH = path.join(REPO_ROOT, 'app/assets/css/main.css');
const LOCALES_DIR = path.join(REPO_ROOT, 'packages/i18n-app/messages');
const PUBLIC_DIR = path.join(REPO_ROOT, 'public');

// Symbols used in shortcut/comparison copy that fall back to the OS UI font (absent from upstream Noto Sans).
const SYSTEM_FALLBACK_SYMBOLS = new Set([0x2192, 0x2265, 0x2318]);

interface IFontFaceSubset {
    style: string;
    url: string;
    ranges: Array<[number, number]>;
}

function parseUnicodeRange(value: string): Array<[number, number]> {
    return value
        .split(',')
        .map((token) => token.trim())
        .filter(Boolean)
        .map((token) => {
            const match = /^U\+([0-9A-F]+)(?:-([0-9A-F]+))?$/iu.exec(token);
            if (!match?.[1]) {
                throw new Error(`Invalid unicode-range token: ${token}`);
            }
            const start = Number.parseInt(match[1], 16);
            const end = match[2] ? Number.parseInt(match[2], 16) : start;
            return [start, end] as [number, number];
        });
}

function parseNotoFontFaces(css: string): IFontFaceSubset[] {
    const faces: IFontFaceSubset[] = [];
    for (const match of css.matchAll(/@font-face\s*\{([\s\S]*?)\}/gu)) {
        const body = match[1] ?? '';
        if (!body.includes("'EVB Noto Sans'")) {
            continue;
        }
        const style = /font-style:\s*([^;]+);/u.exec(body)?.[1]?.trim() ?? '';
        const url = /src:\s*url\(['"](\/fonts\/noto-sans\/[^'"]+\.woff2)['"]\)/u.exec(body)?.[1] ?? '';
        const rangeText = /unicode-range:\s*([\s\S]*?);/u.exec(body)?.[1] ?? '';
        faces.push({
            style,
            url,
            ranges: parseUnicodeRange(rangeText),
        });
    }
    return faces;
}

function inRanges(codepoint: number, ranges: ReadonlyArray<[number, number]>) {
    return ranges.some(([start, end]) => codepoint >= start && codepoint <= end);
}

describe('Noto Sans unicode-range subsets', () => {
    it('ships valid local WOFF2 subsets covering every Noto Sans glyph across all 9 locales', () => {
        const mainCss = readFileSync(MAIN_CSS_PATH, 'utf8');
        const faces = parseNotoFontFaces(mainCss);
        expect(faces.length).toBeGreaterThanOrEqual(4);

        for (const face of faces) {
            const filePath = path.join(PUBLIC_DIR, face.url.slice(1));
            const bytes = readFileSync(filePath);
            expect(bytes.subarray(0, 4).toString('ascii')).toBe('wOF2');
            expect(face.ranges.length).toBeGreaterThan(0);
        }

        const normalLatin = faces.find((face) => face.style === 'normal' && face.url.endsWith('/noto-sans-latin-variable.woff2'));
        const normalCyrillic = faces.find((face) => face.style === 'normal' && face.url.endsWith('/noto-sans-cyrillic-variable.woff2'));
        expect(normalLatin).toBeDefined();
        expect(normalCyrillic).toBeDefined();

        const latinSize = readFileSync(path.join(PUBLIC_DIR, normalLatin!.url.slice(1))).byteLength;
        expect(latinSize).toBeLessThan(80 * 1024);

        const localeFiles = readdirSync(LOCALES_DIR)
            .filter((file) => file.endsWith('.ts'))
            .sort();
        expect(localeFiles).toHaveLength(9);

        const primaryRanges = [...normalLatin!.ranges, ...normalCyrillic!.ranges];
        const uncovered: string[] = [];
        for (const file of localeFiles) {
            const content = readFileSync(path.join(LOCALES_DIR, file), 'utf8');
            for (const ch of content) {
                const cp = ch.codePointAt(0)!;
                if (cp <= 0x20 || SYSTEM_FALLBACK_SYMBOLS.has(cp)) {
                    continue;
                }
                if (!inRanges(cp, primaryRanges)) {
                    uncovered.push(`${file}: ${ch} (U+${cp.toString(16).toUpperCase().padStart(4, '0')})`);
                }
            }
        }
        expect(uncovered).toEqual([]);
    });
});
