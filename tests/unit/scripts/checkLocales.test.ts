import { describe, expect, it } from 'vitest';
import { checkDesktopLocaleSource } from '@scripts/checkDesktopLocales';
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

describe('desktop visible text checks', () => {
    const file = 'desktop/src/example.rs';
    const keys = new Set(['errors.save.nativeFailure', 'menu.open']);
    it('rejects hard-coded widget text, missing keys and direct raw errors', () => {
        expect(checkDesktopLocaleSource(file, 'fn f(){ div().child("Definitely unlocalized"); }', keys)).toEqual([
            file + ':1: literal visible child text; use the catalogue',
        ]);
        expect(checkDesktopLocaleSource(file, 'fn f(){ div().child("Open"); div().child(strings.text("menu.opne")); }', keys)).toHaveLength(
            2,
        );
        expect(checkDesktopLocaleSource(file, 'fn f(){ match code {"a"=>"menu.opne",_=>"menu.open"} }', keys)).toHaveLength(1);
        expect(
            checkDesktopLocaleSource(
                file,
                'fn f(){ editor.feedback(error.message); ToastItem::new("id", Tone::Error, error.message); }',
                keys,
            ),
        ).toHaveLength(2);
        expect(checkDesktopLocaleSource(file, 'fn f(){ div().child(r#"English sentence"#); }', keys)).toHaveLength(1);
    });
    it('accepts diagnostic details and ignores tests but not production after test fields', () => {
        expect(
            checkDesktopLocaleSource(
                file,
                'fn f(){ let e=Error::new("io","Technical English"); div().child(strings.text("menu.open")); item.details(e.message); } // .child("wrong")\n#[cfg(test)] mod tests { #[test] fn f(){ div().child("English fixture"); } }',
                keys,
            ),
        ).toEqual([]);
        expect(
            checkDesktopLocaleSource(
                file,
                'struct S { #[cfg(test)] diagnostic:bool, actual:bool } fn paint(){div().child("Bad label");}',
                keys,
            ),
        ).toHaveLength(1);
        expect(checkDesktopLocaleSource(file, 'fn f(){ text(value,"id"); div().child(format!("v{version}")); }', keys)).toEqual([]);
        expect(checkDesktopLocaleSource(file, 'fn f(){ div().child("Open"); }', keys, new Set([file]))).toHaveLength(1);
    });
});
