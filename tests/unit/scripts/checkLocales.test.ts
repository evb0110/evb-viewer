import { describe, expect, it } from 'vitest';
import { checkLocaleParity, checkNoEnglishSchemaFallbackImport } from '@scripts/checkLocales';

const schema = {
    actions: {
        cancel: 'Cancel',
        save: 'Save {name}',
    },
    title: 'Example',
};

describe('locale parity checker', () => {
    it('reports every missing key with its locale', () => {
        expect(checkLocaleParity('desktop', schema, { de: { actions: { cancel: 'Abbrechen' } } })).toEqual([
            'desktop locale "de" missing key "actions.save"',
            'desktop locale "de" missing key "title"',
        ]);
    });

    it('rejects English fallback aliases for the landing target', () => {
        expect(
            checkNoEnglishSchemaFallbackImport('landing', 'de.ts', "import en from './en';\nexport default {section: en.section};"),
        ).toEqual(['landing locale file "de.ts" imports the English schema as a fallback; define its keys explicitly']);
    });
});
