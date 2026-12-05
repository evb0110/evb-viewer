import {describe, expect, it} from 'vitest';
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
                rules: {[ruleName]: stylelintConfig.rules[ruleName]},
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
        ).resolves.toMatchObject([{rule: 'evb/known-custom-properties'}]);
    });

    const codeFilename = 'app/components/fixture.css';

    it.each(['--ui-shadow-lg', '--ui-border-hover', '--ui-color-primary-400', '--ui-error-50', '--ui-error-400', '--ui-error-600'])(
        'rejects undefined Nuxt UI token %s',
        async (token) => {
            await expect(
                lintStyle('evb/known-custom-properties', `.fixture { color: var(${token}); }`, codeFilename),
            ).resolves.toMatchObject([{rule: 'evb/known-custom-properties'}]);
        },
    );

    it('recognizes the Nuxt UI error palette and the app foreground override', async () => {
        await expect(
            lintStyle(
                'evb/known-custom-properties',
                '.fixture { color: var(--ui-primary-fg); border-color: var(--ui-color-error-400) var(--ui-color-error-600); background: var(--ui-color-error-50); }',
                codeFilename,
            ),
        ).resolves.toHaveLength(0);
    });

    it.each([
        'width: 12px',
        'padding: 0.375rem',
        'padding: 0 0.5rem',
        'margin: 0 12px',
        'inset-inline: auto -0.4em',
        'border-radius: var(--app-radius-xs) / .375rem',
        'height: var(--toolbar-control-height, 2.25rem)',
        'min-width: calc(var(--app-toolbar-control-size, 2.25rem) * 2)',
        'background: #fff',
        'background: url("icon.svg#arrow") center / contain no-repeat rgb(255 255 255)',
        'background: var(--app-window-bg, #fff)',
        'border: 1px solid rgba(0, 0, 0, .2)',
        'border-inline-end: 1px solid hsl(120 10% 20%)',
    ])('requires a token for %s', async (declaration) => {
        await expect(lintStyle('evb/chrome-values', `.fixture { ${declaration}; }`, codeFilename)).resolves.toMatchObject([
            {rule: 'evb/chrome-values'},
        ]);
    });

    it('allows zero, tokens, hairline borders, image data and intrinsic geometry', async () => {
        const valid = `.fixture {
            padding: 0 0px .0em -0.0rem;
            margin: auto var(--app-space-3xl);
            height: var(--toolbar-control-height, var(--app-toolbar-control-size));
            width: min(100%, 32rem);
            min-height: var(--app-content-height, 0px);
            background: url("icon.svg#abc") center / contain no-repeat;
            background: linear-gradient(#000, #fff);
            border: 1px solid color-mix(in oklab, var(--ui-border), transparent);
            border-block-start: 1px solid currentcolor;
            mask: linear-gradient(#000, transparent);
        }`;
        await expect(lintStyle('evb/chrome-values', valid, codeFilename)).resolves.toHaveLength(0);
    });

    it('rejects raw font sizes and z-indexes through Stylelint', async () => {
        await expect(
            lintStyle(
                'declaration-property-value-disallowed-list',
                '.fixture { font-size: var(--app-font-size); z-index: var(--app-z); }',
                codeFilename,
            ),
        ).resolves.toHaveLength(0);
        await expect(
            lintStyle('declaration-property-value-disallowed-list', '.fixture { font-size: 1rem; z-index: 2; }', codeFilename),
        ).resolves.toHaveLength(2);
    });

    it('requires tokens for literal foreground, background, and border colors', async () => {
        const rawColors = `.fixture {
            color: red;
            background-color: #fff;
            border-color: rgb(0 0 0);
        }`;
        const invalid = await stylelint.lint({code: rawColors, codeFilename, config: stylelintConfig});
        expect(invalid.results.flatMap((result) => result.warnings.map((warning) => warning.rule))).toEqual(
            Array<string>(3).fill('declaration-property-value-disallowed-list'),
        );

        const valid = await stylelint.lint({
            code: `.fixture {
                color: var(--ui-text);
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

    it('rejects unapproved important declarations through Stylelint', async () => {
        await expect(lintStyle('evb/important-policy', '.fixture { color: red; }', 'app/components/fixture.css')).resolves.toHaveLength(0);
        await expect(
            lintStyle(
                'evb/important-policy',
                '/* css-important-allow: native override */\n.fixture { color: red !important; }',
                'app/components/fixture.css',
            ),
        ).resolves.toHaveLength(0);
        await expect(
            lintStyle('evb/important-policy', '.fixture { color: red !important; }', 'app/components/fixture.css'),
        ).resolves.toMatchObject([{rule: 'evb/important-policy'}]);
    });

    it('rejects invalid app-owned style asset names and CSS extensions', async () => {
        await expect(
            lintStyle('evb/style-asset-conventions', '.fixture { color: red; }', 'app/assets/css/_good-name.scss'),
        ).resolves.toHaveLength(0);
        await expect(
            lintStyle('evb/style-asset-conventions', '.fixture { color: red; }', 'app/assets/css/Bad_Name.css'),
        ).resolves.toHaveLength(2);
    });

    it('rejects invalid media queries and unknown property values in standalone CSS files', async () => {
        const badResult = await stylelint.lint({
            code: '@media (min-width: ) { .fixture { color: not-a-real-color; } }',
            codeFilename: 'app/components/fixture.css',
            config: stylelintConfig,
        });
        expect((badResult.results[0]?.warnings ?? []).map((warning) => warning.rule)).toEqual(
            expect.arrayContaining(['declaration-property-value-no-unknown', 'media-query-no-invalid']),
        );

        const goodResult = await stylelint.lint({
            code: '@media (width >= 48rem) { .fixture { color: var(--app-space-sm); } }',
            codeFilename: 'app/components/fixture.css',
            config: stylelintConfig,
        });
        expect(goodResult.results[0]?.warnings ?? []).toHaveLength(0);
    });
});
