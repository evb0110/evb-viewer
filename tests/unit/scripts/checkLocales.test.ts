import { describe, expect, it } from 'vitest';
import de from '@i18n-app/messages/de';
import en from '@i18n-app/messages/en';
import es from '@i18n-app/messages/es';
import fr from '@i18n-app/messages/fr';
import itMessages from '@i18n-app/messages/it';
import nl from '@i18n-app/messages/nl';
import pt from '@i18n-app/messages/pt';
import ptBr from '@i18n-app/messages/ptBr';
import ru from '@i18n-app/messages/ru';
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
    it('uses German quotation marks in the German app messages', () => {
        for (const message of [
            de.errors.save.permissionDenied,
            de.errors.save.fileReadOnly,
            de.errors.save.fileBusy,
            de.errors.save.diskFull,
        ]) {
            expect(message).toContain('„Speichern unter“');
        }
        expect(JSON.stringify(de)).not.toMatch(/[«»]/u);
    });

    it('writes every percentage as its language does', () => {
        const wrong = Object.entries({ de, en, es, fr, it: itMessages, nl, pt, ptBr, ru }).flatMap(([locale, messages]) => {
            const space = ['de', 'es', 'fr', 'ru'].includes(locale) ? '\u00a0' : '';
            return [...JSON.stringify(messages).matchAll(/[\d}](\s?)%/gu)]
                .filter((match) => match[1] !== space)
                .map((match) => `${locale}: ${match.input.slice(Math.max(0, match.index - 30), match.index + 4)}`);
        });
        expect(wrong).toEqual([]);
    });

    it('uses sentence case in Brazilian Portuguese combine and recovery messages', () => {
        expect(ptBr.combinePdf.chooseFiles).toBe('Escolher arquivos');
        expect(ptBr.combinePdf.addMore).toBe('Adicionar mais');
        expect(ptBr.errors.workspace.documentNotReopenedDescription).toContain('em Arquivos recentes.');
        expect(ptBr.errors.workspace.documentNotReopenedDescription).not.toContain('Arquivos Recentes');
    });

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
    });
});

describe('desktop indirect visible literals and technical errors', () => {
    const file = 'desktop/src/example.rs';
    const keys = new Set(['errors.save.nativeFailure', 'menu.open']);
    it('refuses local literals and literal conditional or match branches', () => {
        for (const source of [
            'fn f(){ let s="Please draw it again now"; d.child(s); }',
            'fn f(){ d.child(if a {"Draw it again"} else {"Stop it"}); }',
            'fn f(){ d.child(match x {1=>"Draw it again",_=>{"Stop it"}}); }',
        ]) {
            expect(checkDesktopLocaleSource(file, source, keys)).toContain(file + ':1: literal visible child text; use the catalogue');
        }
    });
    it('refuses direct error constructors and one-hop technical error bindings', () => {
        const expected = file + ':1: technical error text in visible title or description; use localized notice + Details';
        expect(
            checkDesktopLocaleSource(file, 'fn f(){ let title=error.message.clone(); ToastItem::new("id", Tone::Error, title); }', keys),
        ).toEqual([expected]);
        expect(checkDesktopLocaleSource(file, 'fn f(){ d.child(Error::new("io", "Untranslated failure").message); }', keys)).toEqual([
            expected,
        ]);
        expect(
            checkDesktopLocaleSource(
                file,
                'fn f(){ item.description(strings.text("errors.save.nativeFailure").replace("{reason}",&error.message)); }',
                keys,
            ),
        ).toContain(file + ':1: raw error interpolation; use localized notice + Details');
    });
    it('rejects a typo root in a static key table and accepts localized branches, shadowing, Details', () => {
        expect(
            checkDesktopLocaleSource(
                file,
                'fn k(code:&str)->&\'static str {match code {"a"=>"erors.save.nativeFailure",_=>"errors.save.nativeFailure"}}',
                keys,
            ),
        ).toEqual([file + ':1: unknown desktop locale key "erors.save.nativeFailure"']);
        for (const source of [
            'fn f(){ d.child(if yes {strings.text("errors.save.nativeFailure")} else {strings.text("menu.open")}); }',
            'fn f(){ let s="Unlocalized"; {let s=strings.text("menu.open"); d.child(s);} item.details(s); }',
            'fn f(){ let title=error.message; {let title=strings.text("menu.open"); d.child(title);} item.details(title); }',
            'fn f(){ let detail=error.message; ToastItem::error("id", strings.text("menu.open"), None, Some(detail)); }',
        ]) {
            expect(checkDesktopLocaleSource(file, source, keys)).toEqual([]);
        }
    });
});
