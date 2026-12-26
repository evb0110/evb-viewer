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
import { formatTranslationLeaf, isPluralMessage, type TTranslationLeaf } from '@i18n-core';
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

    it('uses each shipped non-English locale’s own quotes and apostrophes consistently', () => {
        function collectStrings(node: unknown, prefix = ''): Array<[string, string]> {
            if (typeof node === 'string') {
                return [[prefix, node]];
            }
            if (isPluralMessage(node)) {
                return Object.entries(node.forms).map(([form, text]) => [`${prefix}[${form}]`, text]);
            }
            if (node && typeof node === 'object') {
                return Object.entries(node).flatMap(([key, value]) => collectStrings(value, prefix ? `${prefix}.${key}` : key));
            }
            return [];
        }

        const disallowedByLocale: ReadonlyArray<readonly [string, Record<string, unknown>, RegExp]> = [
            ['de', de, /["'«»]/u],
            ['es', es, /["'„“”]/u],
            ['fr', fr, /["'„“”]/u],
            ['it', itMessages, /["'„“”]/u],
            ['nl', nl, /["'«»„“”]/u],
            ['pt', pt, /["'„“”]/u],
            ['pt-BR', ptBr, /["'«»„]/u],
            ['ru', ru, /["'„“”]/u],
        ];

        const violations = disallowedByLocale.flatMap(([locale, messages, pattern]) =>
            collectStrings(messages)
                .filter(([key, value]) => key !== 'searchResults.enterSearchHint' && pattern.test(value))
                .map(([key, value]) => `${locale}.${key}: ${value}`),
        );
        expect(violations).toEqual([]);
    });

    it('uses explicit plural zero forms in Portuguese and Brazilian Portuguese', () => {
        function collectPlurals(node: unknown, prefix = ''): Array<[string, TTranslationLeaf]> {
            if (isPluralMessage(node)) {
                return [[prefix, node]];
            }
            if (node && typeof node === 'object') {
                return Object.entries(node).flatMap(([key, value]) => collectPlurals(value, prefix ? `${prefix}.${key}` : key));
            }
            return [];
        }

        for (const [locale, messages] of [
            ['pt', pt],
            ['pt-BR', ptBr],
        ] as const) {
            const missingZero = collectPlurals(messages)
                .filter(([, leaf]) => isPluralMessage(leaf) && leaf.forms.zero === undefined)
                .map(([key]) => `${locale}.${key}`);
            expect(missingZero).toEqual([]);
        }

        expect(formatTranslationLeaf(pt.assistant.favoriteCount, { count: 0 }, 'pt')).toBe('0 favoritos');
        expect(formatTranslationLeaf(ptBr.assistant.favoriteCount, { count: 0 }, 'pt-BR')).toBe('0 favoritos');
        expect(formatTranslationLeaf(pt.combinePdf.fileCount, { count: 0 }, 'pt')).toBe('0 ficheiros');
        expect(formatTranslationLeaf(ptBr.combinePdf.fileCount, { count: 0 }, 'pt-BR')).toBe('0 arquivos');
        expect(formatTranslationLeaf(pt.taskManager.processCount, { count: 0 }, 'pt')).toBe('0 processos');
        expect(formatTranslationLeaf(ptBr.taskManager.processCount, { count: 0 }, 'pt-BR')).toBe('0 processos');
        expect(formatTranslationLeaf(pt.ocr.allPages, { count: 0 }, 'pt')).toBe('0 páginas');
        expect(formatTranslationLeaf(ptBr.ocr.allPages, { count: 0 }, 'pt-BR')).toBe('0 páginas');
    });

    it('keeps repaired meaning, grammar, register, terminology, and compact status labels intact', () => {
        // Russian margin badge labels all four edges distinctly in left/top/right/bottom order.
        expect(ru.scanCleanup.settingsBadges.items.marginsMm).toBe(
            'Поля: слева {left} / сверху {top} / справа {right} / снизу {bottom} мм',
        );
        expect(ru.menu.zoomWindow).toBe('Изменить размер');
        expect(ru.menu.removeUnavailableRecentFiles).toBe('Убрать недоступные файлы');
        expect(ru.relativeTime.oneMinuteAgo).toBe('1 минуту назад');
        expect(ru.assistant.imageDimensionsTooLarge).toContain('{maxPixels} Мп');
        expect(ru.errors.file.notDjvu).not.toContain('исходного источника');
        expect(ru.errors.file.notDjvuHtml).not.toContain('исходного источника');
        expect(ru.optimizePdf.custom.scopeAll.length).toBeLessThanOrEqual(35);

        // Dutch save status distinction and print summary word order.
        expect(nl.status.savingChanges).not.toBe(nl.status.saveChanges);
        expect(formatTranslationLeaf(nl.print.summary, { count: 2, layout: '1 per vel', orientation: 'Staand' }, 'nl')).toBe(
            '2 pagina’s afdrukken met 1 per vel en oriëntatie Staand.',
        );

        // Spanish meaning and informal tú register consistency.
        expect(es.ocr.qualityProfile.options['poor-scan']).toBe('Escaneo deficiente');
        expect(es.settings.authorPlaceholder).toMatch(/^Tu /u);
        expect(es.searchResults.showingRange).toContain('Continúa');
        expect(es.scanCleanup.sourceTextOmitted).toContain('Ejecuta OCR');
        expect(es.errors.workspace.documentExposed).toContain('No inicies');
        expect(es.errors.save.assistantRemovedDescription.forms.one).toContain('Si guardas');
        expect(es.errors.save.assistantRemovedDescription.forms.other).toContain('tus cambios');

        // Singular-safe Flate image counts in French and Italian.
        expect(formatTranslationLeaf(fr.optimizePdf.summary.flateImages, { count: 1 }, 'fr')).toBe('1 Flate/brut');
        expect(formatTranslationLeaf(itMessages.optimizePdf.summary.flateImages, { count: 1 }, 'it')).toBe('Flate/non compresse: 1');

        // Portuguese save/quote/dash/annotation consistency.
        expect(pt.toolbar.saveOptions).toBe('Opções para guardar');
        expect(pt.errors.file.recoveryKeptOriginal).toContain('guardá-lo');
        expect(pt.errors.save.otherFailure).toContain('«Guardar como»');
        expect(ptBr.errors.save.otherFailure).toContain('“Salvar como”');
        expect(pt.contextMenu.citedPages).toContain('–');
        expect(ptBr.contextMenu.citedPages).toContain('–');
        expect(ptBr.annotations.squiggleLabel).toBe(ptBr.annotations.squiggly);

        // Grammatical interpolation for scan cleanup preview/zone handles across all 8 non-English locales.
        expect(
            formatTranslationLeaf(
                de.scanCleanup.preview.resizeContent,
                { half: de.scanCleanup.preview.outputHalf.left, direction: de.scanCleanup.preview.resizeDirections.e },
                'de',
            ),
        ).toBe('Größe des Inhaltsrahmens für die linke Hälfte ändern (rechter Rand)');
        expect(formatTranslationLeaf(de.scanCleanup.zones.resizeHandle, { direction: de.scanCleanup.zones.corners.nw }, 'de')).toBe(
            'Bereich skalieren (obere linke Ecke)',
        );
        expect(
            formatTranslationLeaf(
                pt.scanCleanup.preview.resizeContent,
                { half: pt.scanCleanup.preview.outputHalf.left, direction: pt.scanCleanup.preview.resizeDirections.n },
                'pt',
            ),
        ).toBe('Redimensione a caixa de conteúdo da metade esquerda a partir de borda superior');
        expect(
            formatTranslationLeaf(
                ptBr.scanCleanup.preview.resizeContent,
                { half: ptBr.scanCleanup.preview.outputHalf.right, direction: ptBr.scanCleanup.preview.resizeDirections.w },
                'pt-BR',
            ),
        ).toBe('Redimensione a caixa de conteúdo da metade direita a partir de borda esquerda');
        expect(
            formatTranslationLeaf(
                nl.scanCleanup.preview.resizeContent,
                { half: nl.scanCleanup.preview.outputHalf.left, direction: nl.scanCleanup.preview.resizeDirections.w },
                'nl',
            ),
        ).toBe('Wijzig het formaat van het inhoudsvak voor de linkerhelft vanaf de linkerrand');
        expect(formatTranslationLeaf(fr.scanCleanup.zones.resizeHandle, { direction: fr.scanCleanup.zones.corners.nw }, 'fr')).toBe(
            'Redimensionner la zone depuis le coin supérieur gauche',
        );
        expect(
            formatTranslationLeaf(itMessages.scanCleanup.zones.resizeHandle, { direction: itMessages.scanCleanup.zones.corners.nw }, 'it'),
        ).toBe('Ridimensiona la zona dall’angolo superiore sinistro');

        // Shadow home validation errors match each locale's assistant.shadowHomePath label terminology.
        const shadowExpectations = [
            [de.dialogs.agentAssistant, 'Shadow-Home-Verzeichnis'],
            [es.dialogs.agentAssistant, 'directorio de inicio alternativo'],
            [fr.dialogs.agentAssistant, 'répertoire personnel alternatif'],
            [itMessages.dialogs.agentAssistant, 'directory home alternativa'],
            [nl.dialogs.agentAssistant, 'alternatieve homemap'],
            [pt.dialogs.agentAssistant, 'diretório pessoal alternativo'],
            [ptBr.dialogs.agentAssistant, 'diretório pessoal alternativo'],
            [ru.dialogs.agentAssistant, 'теневой домашний каталог'],
        ] as const;
        for (const [dialog, expectedTerm] of shadowExpectations) {
            expect(dialog.shadowSameAsBase.toLowerCase()).toContain(expectedTerm.toLowerCase());
            expect(dialog.shadowCodexOnly.toLowerCase()).toContain(expectedTerm.toLowerCase());
        }

        // Compact status-bar labels fit within the 192px save button slot across every shipped locale.
        for (const [locale, messages] of Object.entries({ de, en, es, fr, it: itMessages, nl, pt, ptBr, ru })) {
            expect(messages.status.saveFailed.length, `${locale}.status.saveFailed`).toBeLessThanOrEqual(29);
            expect(messages.status.savingChanges.length, `${locale}.status.savingChanges`).toBeLessThanOrEqual(29);
        }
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
