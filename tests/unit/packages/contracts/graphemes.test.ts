import { afterEach, describe, expect, it, vi } from 'vitest';

// Clusters on which the Firefox 115 fallback and Intl.Segmenter agree.
const SAMPLES = [
    ['plain', 'abc', ['a', 'b', 'c']],
    ['combining accent', 'e\u0301te\u0301', ['e\u0301', 't', 'e\u0301']],
    ['skin tone', 'a👍🏽b', ['a', '👍🏽', 'b']],
    ['ZWJ family', '👨‍👩‍👧!', ['👨‍👩‍👧', '!']],
    ['flags', '🇺🇦🇫🇷', ['🇺🇦', '🇫🇷']],
    ['subdivision flag', '🏴󠁧󠁢󠁳󠁣󠁴󠁿x', ['🏴󠁧󠁢󠁳󠁣󠁴󠁿', 'x']],
    ['text presentation', '☺︎.', ['☺︎', '.']],
    ['CRLF', 'a\r\nb', ['a', '\r\n', 'b']],
    ['Hebrew niqqud', 'שָׁלוֹם', ['שָׁ', 'ל', 'וֹ', 'ם']],
    ['astral letters', '𝒜𝒝', ['𝒜', '𝒝']],
    ['empty', '', []],
] as const;

async function loadSplitGraphemes(withoutSegmenter: boolean) {
    vi.resetModules();
    if (withoutSegmenter) {
        vi.stubGlobal('Intl', { ...Intl, Segmenter: undefined });
    }
    return (await import('@contracts/graphemes')).splitGraphemes;
}

afterEach(() => {
    vi.unstubAllGlobals();
});

describe.each([
    ['Intl.Segmenter', false],
    ['the Firefox 115 fallback', true],
])('splitGraphemes with %s', (_, withoutSegmenter) => {
    it.each(SAMPLES)('keeps a %s together', async (_name, text, expected) => {
        const splitGraphemes = await loadSplitGraphemes(withoutSegmenter);
        expect(splitGraphemes(text)).toEqual(expected);
    });

    it('never drops or reorders text', async () => {
        const splitGraphemes = await loadSplitGraphemes(withoutSegmenter);
        const text = '\u0301\u200Dé🇺🇦🇺 a\u200D\r\n\uFE0F';
        expect(splitGraphemes(text).join('')).toBe(text);
    });
});
