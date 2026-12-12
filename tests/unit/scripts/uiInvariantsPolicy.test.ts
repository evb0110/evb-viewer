import { globSync, readFileSync } from 'node:fs';
import { basename, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { NodeTypes, type ElementNode, type RootNode, type TemplateChildNode } from '@vue/compiler-dom';
import ts from 'typescript';
import { beforeAll, describe, expect, it } from 'vitest';
import { parse, type SFCDescriptor } from 'vue/compiler-sfc';
import { READER_COMMAND_DESCRIPTORS } from '@contracts/readerCommands';

const repoRoot = fileURLToPath(new URL('../../../', import.meta.url));
const ICON_TOKEN = /(?<![\w:$/-])(?:i-(?:ph|circle-flags)-|(?:ph|circle-flags|evb):)[a-z0-9-]+(?![\w:$/{.-])/gu;
// Startup events and performance marks share the evb: namespace with icons.
const STARTUP_LABEL =
    /\b(?:new Event|markStartupMetricOnce|traceRendererStartup)\(\s*['"]evb:[^'"\n]*['"]|\bconst \w+_EVENT_NAME\s*=\s*['"]evb:[^'"\n]*['"]|\btype TStartupMetric\s*=[^;]+/gu;
// The fix, shown when the rule fails.
const ACCENT_TOGGLE_FIX =
    'Selection stays neutral ("Selection has two neutral looks" in app/assets/css/main.css): use color="neutral" with a fixed variant. ' +
    'Add class="app-choice-toggle" for a choice in a group, or style a standalone toggle with --app-control-active-bg and --app-control-active-border.';
const PRIMARY_LITERAL = /(['"`])primary\1/u;

/** Reads a static attribute or a `v-bind` with a static argument. Props spread by `v-bind="object"` are not visible here. */
function readTemplateProp(element: ElementNode, name: string) {
    for (const prop of element.props) {
        if (prop.type === NodeTypes.ATTRIBUTE && prop.name === name) {
            return { bound: false, text: prop.value?.content ?? '' };
        }
        if (
            prop.type === NodeTypes.DIRECTIVE &&
            prop.name === 'bind' &&
            prop.arg?.type === NodeTypes.SIMPLE_EXPRESSION &&
            prop.arg.isStatic &&
            prop.arg.content === name
        ) {
            return { bound: true, text: prop.exp?.loc.source ?? '' };
        }
    }
    return undefined;
}

function collectAccentedToggles(file: string, ast: RootNode | undefined) {
    const accented: string[] = [];
    const visit = (children: TemplateChildNode[]) => {
        for (const child of children) {
            if (child.type !== NodeTypes.ELEMENT) {
                continue;
            }
            const color = readTemplateProp(child, 'color');
            const isToggle =
                readTemplateProp(child, 'aria-pressed') !== undefined ||
                (readTemplateProp(child, 'role')?.text === 'switch' && readTemplateProp(child, 'aria-checked') !== undefined);
            if (isToggle && color && (color.bound ? PRIMARY_LITERAL.test(color.text) : color.text === 'primary')) {
                accented.push(`${file}:${child.loc.start.line} <${child.tag}> color=${color.text}`);
            }
            visit(child.children);
        }
    };
    visit(ast?.children ?? []);
    return accented;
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
    let appSfcs: Array<{ file: string; descriptor: SFCDescriptor; errors: ReturnType<typeof parse>['errors'] }>;

    beforeAll(() => {
        registeredIcons = readRegisteredIcons();
        appSources = globSync('app/**/*.{vue,ts}', {
            cwd: repoRoot,
            exclude: ['**/*.test.ts', '**/*.spec.ts'],
        })
            .sort()
            .map((file) => [file, readFileSync(join(repoRoot, file), 'utf8')]);
        appSfcs = appSources
            .filter(([file]) => file.endsWith('.vue'))
            .map(([file, source]) => ({ file, ...parse(source, { filename: file, sourceMap: false }) }));
    });

    it('registers every custom icon SVG and provides an SVG for every custom icon', () => {
        const { custom } = registeredIcons;
        const svgIcons = globSync('app/assets/icons/*.svg', { cwd: repoRoot }).map((file) => `evb:${basename(file, '.svg')}`);

        expect([...custom].sort()).toEqual(svgIcons.sort());
    });

    it('registers static app icons and the icons used by reader commands', () => {
        const { bundled, custom } = registeredIcons;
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
        for (const [command, { icon }] of Object.entries(READER_COMMAND_DESCRIPTORS)) {
            if (!registered.has(icon)) {
                missing.add(`packages/contracts/readerCommands.ts: ${command} uses ${icon}`);
            }
        }

        expect([...missing], 'Register these icons in nuxt.config.ts').toEqual([]);
    });

    it('orders top-level Vue blocks as template, script, then style', () => {
        const outOfOrder: string[] = [];
        for (const { file, descriptor, errors } of appSfcs) {
            expect(errors, file).toEqual([]);
            const { template, script, scriptSetup, styles } = descriptor;
            const scripts = [script, scriptSetup].filter((block) => block !== null).sort((a, b) => a.loc.start.offset - b.loc.start.offset);
            const blocks = [template, ...scripts, ...styles].filter((block) => block !== null);
            const starts = blocks.map((block) => block.loc.start.offset);
            if (starts.toSorted((a, b) => a - b).some((start, index) => start !== starts[index])) {
                outOfOrder.push(file);
            }
        }

        expect(outOfOrder).toEqual([]);
    });

    it('keeps the accent off pressed toggles and checked switches', () => {
        expect(
            appSfcs.flatMap(({ file, descriptor }) => collectAccentedToggles(file, descriptor.template?.ast)),
            ACCENT_TOGGLE_FIX,
        ).toEqual([]);
    });

    it('reports accent colors on toggle-state elements only', () => {
        const fixture = [
            '<template>',
            '    <UButton color="primary" aria-pressed="true" />',
            '    <UButton :color="on ? \'primary\' : \'neutral\'" :aria-pressed="on" />',
            '    <UButton role="switch" :aria-checked="on" :color=\'on ? "primary" : "neutral"\' />',
            '    <template v-if="shown">',
            '        <div v-for="item in items" :key="item">',
            '            <UButton :color="item.on ? \'primary\' : \'neutral\'" :aria-pressed="item.on" />',
            '        </div>',
            '    </template>',
            '    <UButton color="primary" />',
            '    <UButton color="neutral" :aria-pressed="on" />',
            "    <UButton :color=\"invalid ? 'error' : 'primary'\" />",
            '    <UButton role="radio" :aria-checked="on" color="primary" />',
            '</template>',
        ].join('\n');
        const { descriptor } = parse(fixture, { filename: 'fixture.vue', sourceMap: false });

        expect(collectAccentedToggles('fixture.vue', descriptor.template?.ast)).toEqual([
            'fixture.vue:2 <UButton> color=primary',
            "fixture.vue:3 <UButton> color=on ? 'primary' : 'neutral'",
            'fixture.vue:4 <UButton> color=on ? "primary" : "neutral"',
            "fixture.vue:7 <UButton> color=item.on ? 'primary' : 'neutral'",
        ]);
    });
});
