import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { AVAILABLE_OCR_LANGUAGES } from '@contracts/ocrLanguages';
import { identifyTextLanguage } from '@scripts/lib/identifyTextLanguage';
import { cropPgmToPng, extractCheckpointParagraphs, parsePnmHeader, stagePinnedOcrModel } from '@scripts/lib/ocrLanguageBenchmarkEngine';
import { foldOcrLanguageText } from '@scripts/lib/ocrLanguageFeatures';
import { scoreLatinProbes } from '@scripts/ocrLanguageProbeBenchmark';

const reference = Array.from({ length: 150 }, (_, i) => ['winter', 'café', 'early', 'morning', 'evening'][i % 5]).join(' ');
const trials = AVAILABLE_OCR_LANGUAGES.filter(({ script }) => script === 'latin').flatMap(({ code }) =>
    Array.from({ length: 3 }, () => ({
        code,
        predicted: code,
        confident: true,
        margin: 1,
        expectedText: reference,
        recognizedText: reference,
    })),
);

describe('Latin probe controls', () => {
    it('describes the native production probe, not a dictionary-free model comparison', async () => {
        const guide = await readFile('scripts/fixtures/ocr-language-detection-corpus/README.md', 'utf8');
        const publicControls = guide.split('## Optional private book check')[0]!;
        expect(publicControls).not.toMatch(/dictionaries off|without dictionaries/iu);
        expect(publicControls).toMatch(/native.*balanced/isu);
        expect(publicControls).toMatch(/model dictionaries (?:active|enabled)/iu);
    });

    it('rejects confident identifications from truncated or unrelated readings', () => {
        const recovered = (recognizedText: string) => scoreLatinProbes(trials.map((row) => ({ ...row, recognizedText })));
        expect(recovered(foldOcrLanguageText(reference)).size).toBe(26);
        expect(() => recovered(reference.split(' ').slice(0, 50).join(' '))).toThrow('Incomplete');
        expect(() => recovered(Array(150).fill('evening').join(' '))).toThrow('Incomplete');
        expect(() => recovered(reference + ' ' + reference)).toThrow('unexpected');
    });

    it('requires readable coverage per language, not a tie on empty recognitions', () => {
        expect(scoreLatinProbes(trials).size).toBe(26);
        expect(() => scoreLatinProbes(trials.slice(1))).toThrow('Missing');
        expect(() => scoreLatinProbes(trials.map((row) => ({ ...row, confident: false })))).toThrow('unreadable');
        expect(() => scoreLatinProbes(trials.map((row) => ({ ...row, predicted: 'eng' })))).toThrow('accuracy');
    });
});

describe('independent OCR language samples', () => {
    it('scores prose not used by the generator, without reading the language model', () => {
        expect(
            identifyTextLanguage(
                'There was no way of knowing whether the road ahead would stay open through the winter. They agreed to send a letter to the village on the other side of the river.',
                'latin',
            ),
        ).toMatchObject({ code: 'eng', plausible: true });
        expect(
            identifyTextLanguage(
                'Во второй половине дня мы подошли к небольшой деревне, которая находилась на берегу реки. На старой карте её название было написано совсем иначе.',
                'cyrillic',
            ),
        ).toMatchObject({ code: 'rus', plausible: true });
    });

    it('keeps diacritics as a bonus but does not rely on preserved accents', () => {
        const passage =
            'Les voyageurs ont quitté leur maison avant le lever du soleil pour suivre le chemin qui longe la rivière. Ils ne savaient pas encore où ils pourraient passer la nuit.';
        expect(identifyTextLanguage(foldOcrLanguageText(passage), 'latin', false)).toMatchObject({ code: 'fra', plausible: true });
        expect(foldOcrLanguageText('Straße Łódź Øst Æsir Œuvre Đà ı Þór ð ſ')).toBe('strasse lodz ost aesir oeuvre da i thor d s');
    });

    it('does not treat garbage or an empty page as reliable evidence', () => {
        for (const text of ['', '01593 !', 'xqz jkxx zyxq bbbb qwxz fvzx jkxxz', 'sssssssssssssssssssssssssssssssss']) {
            expect(identifyTextLanguage(text, 'latin').plausible).toBe(false);
        }
    });
});

describe('Rust OCR language benchmark engine helpers', () => {
    it('refuses unverified traineddata models before launching evb-engine', async () => {
        const dir = await mkdtemp(join(tmpdir(), 'evb-lang-pin-'));
        try {
            await writeFile(join(dir, 'eng.traineddata'), 'not-a-pinned-model');
            await expect(stagePinnedOcrModel(dir, 'eng', dir)).rejects.toThrow('Unverified OCR benchmark input');
        } finally {
            await rm(dir, { recursive: true, force: true });
        }
    });

    it('crops P5 PGM rasters into lossless PNG bytes and rejects invalid rasters', () => {
        const header = new TextEncoder().encode('P5\n10 10\n255\n');
        const pixels = new Uint8Array(100).fill(200);
        const pgm = new Uint8Array(header.byteLength + pixels.byteLength);
        pgm.set(header, 0);
        pgm.set(pixels, header.byteLength);

        expect(parsePnmHeader(pgm)).toMatchObject({ format: 'P5', width: 10, height: 10, channels: 1 });
        const cropped = cropPgmToPng(pgm, [1, 2, 9, 8]);
        expect(cropped).not.toBeNull();
        expect(cropped!.width).toBe(8);
        expect(cropped!.height).toBe(6);
        expect(Array.from(cropped!.png.subarray(0, 8))).toEqual([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
        expect(cropPgmToPng(pgm, [0, 0, 2, 2])).toBeNull();
    });

    it('splits checkpoint layer blocks into paragraphs with matched word confidences', () => {
        const paragraphs = extractCheckpointParagraphs(
            {
                blocks: [
                    {
                        lines: [
                            { words: [{ text: 'Hello', bbox: [0, 0, 10, 10] }] },
                            { paragraphBreak: true, words: [{ text: 'Hello', bbox: [0, 20, 10, 30] }] },
                        ],
                    },
                ],
            },
            [
                { text: 'Hello', bbox: [0, 0, 10, 10], confidence: 92 },
                { text: 'Hello', bbox: [0, 20, 10, 30], confidence: 24 },
            ],
        );
        expect(paragraphs).toEqual([
            [{ text: 'Hello', bbox: [0, 0, 10, 10], confidence: 92 }],
            [{ text: 'Hello', bbox: [0, 20, 10, 30], confidence: 24 }],
        ]);
    });
});
