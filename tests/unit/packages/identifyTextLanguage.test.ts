import { describe, expect, it } from 'vitest';
import { identifyTextLanguage } from '@scripts/lib/identifyTextLanguage';
import { foldOcrLanguageText } from '@scripts/lib/ocrLanguageFeatures';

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
