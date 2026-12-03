import {globSync, readFileSync} from 'node:fs';
import {basename, join} from 'node:path';
import {fileURLToPath} from 'node:url';
import ts from 'typescript';
import {beforeAll, describe, expect, it} from 'vitest';
import {parse} from 'vue/compiler-sfc';
import {READER_COMMAND_DESCRIPTORS} from '@contracts/readerCommands';

const repoRoot = fileURLToPath(new URL('../../../', import.meta.url));
const ICON_TOKEN = /(?<![\w:$/-])(?:i-(?:ph|circle-flags)-|(?:ph|circle-flags|evb):)[a-z0-9-]+(?![\w:$/{.-])/gu;
// Startup events and performance marks share the evb: namespace with icons.
const STARTUP_LABEL =
    /\b(?:new Event|markStartupMetricOnce|traceRendererStartup)\(\s*['"]evb:[^'"\n]*['"]|\bconst \w+_EVENT_NAME\s*=\s*['"]evb:[^'"\n]*['"]|\btype TStartupMetric\s*=[^;]+/gu;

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
});
