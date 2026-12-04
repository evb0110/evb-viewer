import {globSync, readFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {basename, join} from 'node:path';
import {fileURLToPath} from 'node:url';
import stylelint from 'stylelint';
import ts from 'typescript';
import {beforeAll, describe, expect, it} from 'vitest';
import {parse} from 'vue/compiler-sfc';
import {READER_COMMAND_DESCRIPTORS} from '@contracts/readerCommands';

const repoRoot = fileURLToPath(new URL('../../../', import.meta.url));
const ICON_TOKEN = /(?<![\w:$/-])(?:i-(?:ph|circle-flags)-|(?:ph|circle-flags|evb):)[a-z0-9-]+(?![\w:$/{.-])/gu;
// Startup events and performance marks share the evb: namespace with icons.
const STARTUP_LABEL =
    /\b(?:new Event|markStartupMetricOnce|traceRendererStartup)\(\s*['"]evb:[^'"\n]*['"]|\bconst \w+_EVENT_NAME\s*=\s*['"]evb:[^'"\n]*['"]|\btype TStartupMetric\s*=[^;]+/gu;
const ACCENT_BACKGROUND = /\bvar\(\s*(?:--ui-primary|--app-accent)\s*[,)]/u;
const CSS_STRING = /"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/gsu;
const NOTE_MARKER_NAME = /(?:marker|point_?note|free_?text)/iu;
const SIZE_THRESHOLD_NAME = /(?:threshold|limit|max|size|ratio)/iu;
const SIZE_COMPARISONS = new Set<ts.SyntaxKind>([
    ts.SyntaxKind.LessThanToken,
    ts.SyntaxKind.LessThanEqualsToken,
    ts.SyntaxKind.GreaterThanToken,
    ts.SyntaxKind.GreaterThanEqualsToken,
]);

interface ISelectorNode {
    parent?: ISelectorNode;
    type: string;
    value: string;
}

interface IAttributeSelector extends ISelectorNode {
    attribute: string;
    operator?: string;
}

// Reuse Stylelint's selector parser, including escaped names and functional pseudos.
const requireStylelintDependency = createRequire(import.meta.resolve('stylelint'));
const selectorParser: () => {
    astSync: (selector: string) => {
        nodes: Array<{toString: () => string}>;
        walkAttributes: (visit: (node: IAttributeSelector) => void) => void;
    };
} = requireStylelintDependency('postcss-selector-parser');

interface IPostcssNode {
    parent?: IPostcssNode | undefined;
    selector?: string | undefined;
    type: string;
}

function splitSelectors(selector: string) {
    return selectorParser()
        .astSync(selector)
        .nodes.map((node) => node.toString().trim())
        .filter(Boolean);
}

function resolveRuleSelectors(declaration: IPostcssNode) {
    const rules: string[] = [];
    for (let current = declaration.parent; current; current = current.parent) {
        if (current.type === 'rule' && typeof current.selector === 'string') {
            rules.unshift(current.selector);
        }
    }
    if (rules.length === 0) {
        return [];
    }
    let resolved = [''];
    for (const selector of rules) {
        const parts = splitSelectors(selector);
        const next: string[] = [];
        for (const parent of resolved) {
            for (const part of parts) {
                if (!parent) {
                    next.push(part);
                } else if (part.includes('&')) {
                    next.push(part.replaceAll('&', parent));
                } else {
                    next.push(`${parent} ${part}`);
                }
            }
        }
        resolved = next;
    }
    return resolved;
}

function targetsPressedState(selector: string) {
    let pressed = false;
    selectorParser()
        .astSync(selector)
        .walkAttributes((node) => {
            if (node.attribute !== 'aria-pressed' || node.operator !== '=' || node.value !== 'true') {
                return;
            }
            for (let parent = node.parent; parent; parent = parent.parent) {
                if (parent.type === 'pseudo' && [':not', ':has'].includes(parent.value.toLowerCase())) {
                    return;
                }
            }
            pressed = true;
        });
    return pressed;
}

const neutralPressedBackground: stylelint.Rule = Object.assign(
    (): ReturnType<stylelint.Rule> => (root, result) => {
        root.walkDecls(/^background(?:-color|-image)?$/iu, (declaration) => {
            if (!ACCENT_BACKGROUND.test(declaration.value.replace(CSS_STRING, ''))) {
                return;
            }
            const pressedSelectors = resolveRuleSelectors(declaration).filter(targetsPressedState);
            if (pressedSelectors.length > 0) {
                stylelint.utils.report({
                    message: `Use a neutral pressed-state background in ${pressedSelectors.join(', ')}`,
                    node: declaration,
                    result,
                    ruleName: neutralPressedBackground.ruleName,
                });
            }
        });
    },
    {
        ruleName: 'evb/neutral-pressed-background',
        messages: {},
    },
);

function findLegacyMarkerThresholds(file: string, source: string) {
    const script = file.endsWith('.vue') ? parse(source, {filename: file, sourceMap: false}).descriptor : null;
    const blocks = script ? [script.script, script.scriptSetup].filter((block) => block !== null) : [{content: source}];
    const matches: string[] = [];
    for (const block of blocks) {
        const ast = ts.createSourceFile(`${file}.ts`, block.content, ts.ScriptTarget.Latest, true);
        function visit(node: ts.Node) {
            if (ts.isNumericLiteral(node) && Number(node.text) === 0.02) {
                const declaration = ts.findAncestor(node, ts.isVariableDeclaration);
                const name = declaration?.name.getText(ast) ?? '';
                const comparison = ts.findAncestor(
                    node,
                    (parent) => ts.isBinaryExpression(parent) && SIZE_COMPARISONS.has(parent.operatorToken.kind),
                );
                const geometry = comparison?.getText(ast) ?? '';
                const predicate = ts.findAncestor(node, ts.isFunctionDeclaration)?.name?.text ?? name;
                const namedThreshold = NOTE_MARKER_NAME.test(name) && SIZE_THRESHOLD_NAME.test(name);
                const markerGeometry = NOTE_MARKER_NAME.test(geometry) || NOTE_MARKER_NAME.test(predicate);
                const sizeComparison = /(?:width|height|area|ratio|size)/iu.test(geometry);
                if (namedThreshold || (markerGeometry && sizeComparison)) {
                    matches.push(`${file}: ${namedThreshold ? declaration?.getText(ast) : geometry}`);
                }
            }
            ts.forEachChild(node, visit);
        }
        visit(ast);
    }
    return matches;
}

function readRegisteredIcons() {
    const source = ts.createSourceFile('nuxt.config.ts', readFileSync(join(repoRoot, 'nuxt.config.ts'), 'utf8'), ts.ScriptTarget.Latest);
    let customIcons: ts.Expression | undefined;
    let bundledIcons: ts.Expression | undefined;

    function visit(node: ts.Node) {
        if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && node.name.text === 'EVB_CUSTOM_ICON_NAMES') {
            const value = node.initializer;
            customIcons = value && ts.isAsExpression(value) ? value.expression : value;
        }
        if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && node.expression.text === 'buildIconBundles') {
            bundledIcons = node.arguments[0];
        }
        ts.forEachChild(node, visit);
    }

    function readIconArray(value: ts.Expression | undefined, label: string) {
        if (!value || !ts.isArrayLiteralExpression(value) || value.elements.length === 0) {
            throw new Error(`Expected a nonempty icon list in ${label} in nuxt.config.ts`);
        }
        return value.elements.map((entry) => {
            if (!ts.isStringLiteral(entry)) {
                throw new Error(`Expected a string literal in ${label}: ${entry.getText(source)}`);
            }
            return entry.text;
        });
    }

    visit(source);
    return {
        bundled: readIconArray(bundledIcons, 'buildIconBundles'),
        custom: readIconArray(customIcons, 'EVB_CUSTOM_ICON_NAMES'),
    };
}

describe('App UI policy', () => {
    let registeredIcons: ReturnType<typeof readRegisteredIcons>;
    let appSources: Array<[file: string, source: string]>;

    beforeAll(() => {
        registeredIcons = readRegisteredIcons();
        appSources = globSync('app/**/*.{vue,ts}', {
            cwd: repoRoot,
            exclude: ['**/*.test.ts', '**/*.spec.ts'],
        })
            .sort()
            .map((file) => [file, readFileSync(join(repoRoot, file), 'utf8')]);
    });

    it('registers every custom icon SVG and provides an SVG for every custom icon', () => {
        const {custom} = registeredIcons;
        const svgIcons = globSync('app/assets/icons/*.svg', {cwd: repoRoot}).map((file) => `evb:${basename(file, '.svg')}`);

        expect([...custom].sort()).toEqual(svgIcons.sort());
    });

    it('registers static app icons and the icons used by reader commands', () => {
        const {bundled, custom} = registeredIcons;
        const registered = new Set([...bundled, ...custom]);
        const missing = new Set<string>();
        for (const [file, source] of appSources) {
            for (const [literal] of source.replace(STARTUP_LABEL, '').matchAll(ICON_TOKEN)) {
                const icon = literal.replace(/^i-(ph|circle-flags)-/u, '$1:');
                if (!registered.has(icon)) {
                    missing.add(`${file}: ${icon}`);
                }
            }
        }
        // Reader menus derive i-ph-* classes from the same descriptor names used by the toolbar.
        for (const [command, {icon}] of Object.entries(READER_COMMAND_DESCRIPTORS)) {
            if (!registered.has(icon)) {
                missing.add(`packages/contracts/readerCommands.ts: ${command} uses ${icon}`);
            }
        }

        expect([...missing], 'Register these icons in nuxt.config.ts').toEqual([]);
    });

    it('orders top-level Vue blocks as template, script, then style', () => {
        const outOfOrder: string[] = [];
        for (const [file, source] of appSources) {
            if (!file.endsWith('.vue')) {
                continue;
            }
            const {descriptor, errors} = parse(source, {filename: file, sourceMap: false});
            expect(errors, file).toEqual([]);
            const {template, script, scriptSetup, styles} = descriptor;
            const scripts = [script, scriptSetup].filter((block) => block !== null).sort((a, b) => a.loc.start.offset - b.loc.start.offset);
            const blocks = [template, ...scripts, ...styles].filter((block) => block !== null);
            const starts = blocks.map((block) => block.loc.start.offset);
            if (starts.toSorted((a, b) => a - b).some((start, index) => start !== starts[index])) {
                outOfOrder.push(file);
            }
        }

        expect(outOfOrder).toEqual([]);
    });

    it('keeps pressed-state backgrounds neutral in app styles', async () => {
        const files = globSync('app/**/*.{vue,scss,css}', {
            cwd: repoRoot,
            exclude: ['**/main.css', '**/vendor/**'],
        }).sort();
        const [vueConfig, scssConfig] = await Promise.all([
            stylelint.resolveConfig(join(repoRoot, 'app/fixture.vue')),
            stylelint.resolveConfig(join(repoRoot, 'app/fixture.scss')),
        ]);
        if (!vueConfig?.customSyntax || !scssConfig?.customSyntax) {
            throw new Error('Expected Stylelint parser configurations for Vue and SCSS');
        }
        const {ruleName} = neutralPressedBackground;
        const result = await stylelint.lint({
            cwd: repoRoot,
            files,
            ignoreDisables: true,
            config: {
                customSyntax: scssConfig.customSyntax,
                overrides: [{files: ['**/*.vue'], customSyntax: vueConfig.customSyntax}],
                plugins: [stylelint.createPlugin(ruleName, neutralPressedBackground)],
                rules: {[ruleName]: true},
            },
        });

        expect(result.results.flatMap(({source, warnings}) => warnings.map(({line, text}) => `${source}:${line} ${text}`))).toEqual([]);
    });

    it('detects nested pressed-state accent fills while allowing unpressed controls', async () => {
        const scssConfig = await stylelint.resolveConfig(join(repoRoot, 'app/fixture.scss'));
        if (!scssConfig?.customSyntax) {
            throw new Error('Expected Stylelint SCSS parser configuration');
        }
        const {ruleName} = neutralPressedBackground;
        const result = await stylelint.lint({
            code: [
                '.button[aria-pressed="true"] {',
                '    background-color: var(--app-surface-active);',
                '    &:hover {',
                '        background-color: var(--ui-primary);',
                '    }',
                '}',
                '.button[aria-pressed="false"] {',
                '    &:hover {',
                '        background-color: var(--ui-primary);',
                '    }',
                '}',
                '.button:not([aria-pressed="true"]) {',
                '    &:hover {',
                '        background-color: var(--app-accent);',
                '    }',
                '}',
            ].join('\n'),
            config: {
                customSyntax: scssConfig.customSyntax,
                plugins: [stylelint.createPlugin(ruleName, neutralPressedBackground)],
                rules: {[ruleName]: true},
            },
        });

        expect(result.results.flatMap(({warnings}) => warnings.map(({line, text}) => `${line}:${text}`))).toEqual([
            '4:Use a neutral pressed-state background in .button[aria-pressed="true"]:hover (evb/neutral-pressed-background)',
        ]);
    });

    it('keeps the legacy note-marker size threshold in the Rust parser', () => {
        const rustParser = readFileSync(join(repoRoot, 'native/pdf-page-ops/src/annotation_parse.rs'), 'utf8');
        expect(rustParser).toMatch(/^const MARKER_RECT_THRESHOLD: f64 = 0\.02;$/mu);

        const duplicates = appSources
            .filter(([file]) => file.startsWith('app/modules/pdf-viewer/'))
            .flatMap(([file, source]) => findLegacyMarkerThresholds(file, source));

        expect(duplicates).toEqual([]);
    });
});
