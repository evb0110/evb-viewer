import { describe, expect, it } from 'vitest';
import stylelint from 'stylelint';
const stylelintConfigModule = await import(new URL('../../../stylelint.config.mjs', import.meta.url).href);
const stylelintConfig = stylelintConfigModule.default;
const stylelintCustomPlugins = stylelintConfigModule.stylelintCustomPlugins;

describe('Stylelint invariants', () => {
    async function lintStyle(ruleName: string, code: string, codeFilename: string) {
        const result = await stylelint.lint({
            code,
            codeFilename,
            config: {
                plugins: stylelintCustomPlugins,
                rules: { [ruleName]: stylelintConfig.rules[ruleName] },
            },
        });
        return result.results[0]?.warnings ?? [];
    }

    it('rejects unknown guarded custom properties while allowing known, local, and fallback values', async () => {
        await expect(
            lintStyle('evb/known-custom-properties', '.fixture { color: var(--app-space-sm); }', 'app/components/fixture.css'),
        ).resolves.toHaveLength(0);
        await expect(
            lintStyle(
                'evb/known-custom-properties',
                '.fixture { --app-local: red; color: var(--app-local); background: var(--app-missing, red); }',
                'app/components/fixture.css',
            ),
        ).resolves.toHaveLength(0);
        await expect(
            lintStyle('evb/known-custom-properties', '.fixture { color: var(--app-typo); }', 'app/components/fixture.css'),
        ).resolves.toMatchObject([{ rule: 'evb/known-custom-properties' }]);
    });

    const codeFilename = 'app/components/fixture.css';

    it('requires tokens for literal foreground, background, and border colors', async () => {
        const rawColors = `.fixture {
            color: red;
            background-color: #fff;
            border-color: rgb(0 0 0);
        }`;
        const invalid = await stylelint.lint({ code: rawColors, codeFilename, config: stylelintConfig });
        expect(invalid.results.flatMap((result) => result.warnings.map((warning) => warning.rule))).toEqual(
            Array<string>(3).fill('declaration-property-value-disallowed-list'),
        );

        const valid = await stylelint.lint({
            code: `.fixture {
                color: var(--app-text);
                background-color: transparent;
                border-color: currentcolor;
            }`,
            codeFilename,
            config: stylelintConfig,
        });
        expect(valid.results.flatMap((result) => result.warnings)).toEqual([]);

        const tokenSheet = await stylelint.lint({
            code: `:root {
                color: #ffffff;
                background: #ffffff;
                padding: 0.375rem;
            }`,
            codeFilename: 'app/assets/css/main.css',
            config: stylelintConfig,
        });
        expect(tokenSheet.results.flatMap((result) => result.warnings)).toEqual([]);
    });

    it('rejects body:has() selectors in app stylesheets', async () => {
        await expect(
            lintStyle('evb/no-body-has', 'body:has([role="dialog"]) { --app-z-toast: auto; }', 'app/assets/css/main.css'),
        ).resolves.toMatchObject([{ rule: 'evb/no-body-has' }]);
        await expect(
            lintStyle('evb/no-body-has', 'html[data-modal-open] { --app-z-toast: auto; }', 'app/assets/css/main.css'),
        ).resolves.toHaveLength(0);
    });
});
