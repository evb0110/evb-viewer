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

function extractPropBindingNames(scriptSetupContent: string | undefined): { propsObjects: Set<string>; destructuredProps: Set<string> } {
    const propsObjects = new Set<string>();
    const destructuredProps = new Set<string>();
    if (!scriptSetupContent) {
        return { propsObjects, destructuredProps };
    }
    const source = ts.createSourceFile('setup.ts', scriptSetupContent, ts.ScriptTarget.Latest);

    function isDefinePropsExpr(expr: ts.Expression | undefined): boolean {
        if (!expr) {
            return false;
        }
        const unwrapped = ts.isParenthesizedExpression(expr) ? expr.expression : expr;
        if (!ts.isCallExpression(unwrapped) || !ts.isIdentifier(unwrapped.expression)) {
            return false;
        }
        if (unwrapped.expression.text === 'defineProps') {
            return true;
        }
        return unwrapped.expression.text === 'withDefaults' && isDefinePropsExpr(unwrapped.arguments[0]);
    }

    function collectBindingNames(binding: ts.BindingName) {
        if (ts.isIdentifier(binding)) {
            destructuredProps.add(binding.text);
        } else if (ts.isObjectBindingPattern(binding)) {
            for (const element of binding.elements) {
                collectBindingNames(element.name);
            }
        } else if (ts.isArrayBindingPattern(binding)) {
            for (const element of binding.elements) {
                if (ts.isBindingElement(element)) {
                    collectBindingNames(element.name);
                }
            }
        }
    }

    function visit(node: ts.Node) {
        if (ts.isVariableDeclaration(node) && isDefinePropsExpr(node.initializer)) {
            if (ts.isIdentifier(node.name)) {
                propsObjects.add(node.name.text);
            } else {
                collectBindingNames(node.name);
            }
        }
        ts.forEachChild(node, visit);
    }

    visit(source);
    return { propsObjects, destructuredProps };
}

function findTemplateTypeEscapes(expressionText: string): string[] {
    const trimmed = expressionText.trim();
    if (trimmed.length === 0 || (!trimmed.includes('!') && !/\bas\b/u.test(trimmed))) {
        return [];
    }
    const source = ts.createSourceFile('template.ts', `(${trimmed});`, ts.ScriptTarget.Latest);
    const escapes: string[] = [];
    function visit(node: ts.Node) {
        if (ts.isNonNullExpression(node)) {
            escapes.push(`non-null assertion "${node.getText(source)}"`);
        } else if (ts.isAsExpression(node) && node.type.getText(source) !== 'const') {
            escapes.push(`type assertion "${node.getText(source)}"`);
        }
        ts.forEachChild(node, visit);
    }
    visit(source);
    return escapes;
}

function collectTemplateHardRuleViolations(
    file: string,
    descriptor: SFCDescriptor,
): {
    missingVForKey: string[];
    vIfWithVFor: string[];
    unsafeHtmlOrText: string[];
    vModelOnProp: string[];
    duplicateAttrs: string[];
    staticRadioNames: string[];
    templateTypeEscapes: string[];
} {
    const missingVForKey: string[] = [];
    const vIfWithVFor: string[] = [];
    const unsafeHtmlOrText: string[] = [];
    const vModelOnProp: string[] = [];
    const duplicateAttrs: string[] = [];
    const staticRadioNames: string[] = [];
    const templateTypeEscapes: string[] = [];

    const { propsObjects, destructuredProps } = extractPropBindingNames(descriptor.scriptSetup?.content);

    const visit = (children: TemplateChildNode[]) => {
        for (const child of children) {
            if (child.type === NodeTypes.INTERPOLATION && child.content.type === NodeTypes.SIMPLE_EXPRESSION) {
                for (const escape of findTemplateTypeEscapes(child.content.content)) {
                    templateTypeEscapes.push(`${file}:${child.loc.start.line} {{ ... }} uses ${escape}`);
                }
                continue;
            }
            if (child.type !== NodeTypes.ELEMENT) {
                continue;
            }
            const line = child.loc.start.line;
            let hasVFor = false;
            let hasVIf = false;
            let hasKey = false;
            const seenStaticAttrs = new Set<string>();
            const seenBoundAttrs = new Set<string>();

            for (const prop of child.props) {
                if (prop.type === NodeTypes.ATTRIBUTE) {
                    if (prop.name === 'key') {
                        hasKey = true;
                    }
                    if (seenStaticAttrs.has(prop.name)) {
                        duplicateAttrs.push(`${file}:${line} <${child.tag}> duplicate attribute "${prop.name}"`);
                    }
                    seenStaticAttrs.add(prop.name);
                } else if (prop.type === NodeTypes.DIRECTIVE) {
                    if (prop.name !== 'for' && prop.exp?.type === NodeTypes.SIMPLE_EXPRESSION) {
                        for (const escape of findTemplateTypeEscapes(prop.exp.content)) {
                            templateTypeEscapes.push(`${file}:${line} <${child.tag}> v-${prop.name} uses ${escape}`);
                        }
                    }
                    if (prop.name === 'for') {
                        hasVFor = true;
                    } else if (prop.name === 'if') {
                        hasVIf = true;
                    } else if (prop.name === 'html' || prop.name === 'text') {
                        unsafeHtmlOrText.push(`${file}:${line} <${child.tag}> v-${prop.name}`);
                    } else if (prop.name === 'bind' && prop.arg?.type === NodeTypes.SIMPLE_EXPRESSION && prop.arg.isStatic) {
                        const argName = prop.arg.content;
                        if (argName === 'key') {
                            hasKey = true;
                        }
                        if (seenBoundAttrs.has(argName)) {
                            duplicateAttrs.push(`${file}:${line} <${child.tag}> duplicate :${argName} binding`);
                        }
                        seenBoundAttrs.add(argName);
                    } else if (prop.name === 'model' && prop.exp?.type === NodeTypes.SIMPLE_EXPRESSION) {
                        const target = prop.exp.content.trim();
                        const rootIdent = target.match(/^([A-Za-z_$][\w$]*)/u)?.[1];
                        if (
                            rootIdent &&
                            ((destructuredProps.has(rootIdent) && target === rootIdent) ||
                                (propsObjects.has(rootIdent) && target.startsWith(`${rootIdent}.`)))
                        ) {
                            vModelOnProp.push(`${file}:${line} <${child.tag}> v-model="${target}"`);
                        }
                    }
                }
            }

            if (hasVFor && !hasKey) {
                missingVForKey.push(`${file}:${line} <${child.tag}> v-for without :key`);
            }
            if (hasVFor && hasVIf) {
                vIfWithVFor.push(`${file}:${line} <${child.tag}> combines v-if and v-for`);
            }

            const isRadioGroup =
                child.tag === 'URadioGroup' || (child.tag === 'input' && readTemplateProp(child, 'type')?.text === 'radio');
            if (isRadioGroup) {
                const nameProp = readTemplateProp(child, 'name');
                if (nameProp && !nameProp.bound && nameProp.text.length > 0) {
                    staticRadioNames.push(`${file}:${line} <${child.tag}> static name="${nameProp.text}" (use useId())`);
                }
            }

            visit(child.children);
        }
    };

    visit(descriptor.template?.ast?.children ?? []);
    return { missingVForKey, vIfWithVFor, unsafeHtmlOrText, vModelOnProp, duplicateAttrs, staticRadioNames, templateTypeEscapes };
}

function scriptSetupCallsDefineAsyncComponent(scriptSetupContent: string | undefined): boolean {
    if (!scriptSetupContent || !scriptSetupContent.includes('defineAsyncComponent')) {
        return false;
    }
    const source = ts.createSourceFile('setup.ts', scriptSetupContent, ts.ScriptTarget.Latest);
    let found = false;
    function visit(node: ts.Node) {
        if (found) {
            return;
        }
        if (ts.isCallExpression(node) && ts.isIdentifier(node.expression) && node.expression.text === 'defineAsyncComponent') {
            found = true;
            return;
        }
        ts.forEachChild(node, visit);
    }
    visit(source);
    return found;
}

function scriptHasDefaultExport(scriptContent: string | undefined): boolean {
    if (!scriptContent) {
        return false;
    }
    const source = ts.createSourceFile('script.ts', scriptContent, ts.ScriptTarget.Latest);
    return source.statements.some((stmt) => ts.isExportAssignment(stmt));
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

function readLandingRegisteredIcons() {
    const source = ts.createSourceFile(
        'landing/nuxt.config.ts',
        readFileSync(join(repoRoot, 'landing/nuxt.config.ts'), 'utf8'),
        ts.ScriptTarget.Latest,
    );
    let iconsExpr: ts.Expression | undefined;
    function visit(node: ts.Node) {
        if (
            ts.isPropertyAssignment(node) &&
            ts.isIdentifier(node.name) &&
            node.name.text === 'icons' &&
            ts.isArrayLiteralExpression(node.initializer)
        ) {
            iconsExpr = node.initializer;
        }
        ts.forEachChild(node, visit);
    }
    visit(source);
    if (!iconsExpr || !ts.isArrayLiteralExpression(iconsExpr) || iconsExpr.elements.length === 0) {
        throw new Error('Expected a nonempty icon.clientBundle.icons array in landing/nuxt.config.ts');
    }
    return iconsExpr.elements.map((entry) => {
        if (!ts.isStringLiteral(entry)) {
            throw new Error(`Expected a string literal in landing icons: ${entry.getText(source)}`);
        }
        return entry.text;
    });
}

describe('App UI policy', () => {
    let registeredIcons: ReturnType<typeof readRegisteredIcons>;
    let landingRegisteredIcons: string[];
    let appSources: Array<[file: string, source: string]>;
    let landingSources: Array<[file: string, source: string]>;
    let appSfcs: Array<{ file: string; descriptor: SFCDescriptor; errors: ReturnType<typeof parse>['errors'] }>;
    let allSfcs: Array<{ file: string; descriptor: SFCDescriptor; errors: ReturnType<typeof parse>['errors'] }>;

    beforeAll(() => {
        registeredIcons = readRegisteredIcons();
        landingRegisteredIcons = readLandingRegisteredIcons();
        appSources = globSync('app/**/*.{vue,ts}', {
            cwd: repoRoot,
            exclude: ['**/*.test.ts', '**/*.spec.ts'],
        })
            .sort()
            .map((file) => [file, readFileSync(join(repoRoot, file), 'utf8')]);
        landingSources = globSync('landing/app/**/*.{vue,ts}', {
            cwd: repoRoot,
            exclude: ['**/*.test.ts', '**/*.spec.ts'],
        })
            .sort()
            .map((file) => [file, readFileSync(join(repoRoot, file), 'utf8')]);
        appSfcs = appSources
            .filter(([file]) => file.endsWith('.vue'))
            .map(([file, source]) => ({ file, ...parse(source, { filename: file, sourceMap: false }) }));
        const landingSfcs = landingSources
            .filter(([file]) => file.endsWith('.vue'))
            .map(([file, source]) => ({ file, ...parse(source, { filename: file, sourceMap: false }) }));
        allSfcs = [...appSfcs, ...landingSfcs];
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

    it('registers static landing icons in landing/nuxt.config.ts', () => {
        const registered = new Set(landingRegisteredIcons);
        const missing = new Set<string>();
        for (const [file, source] of landingSources) {
            for (const [literal] of source.matchAll(ICON_TOKEN)) {
                const icon = literal.replace(/^i-(ph|circle-flags)-/u, '$1:');
                if (!registered.has(icon)) {
                    missing.add(`${file}: ${icon}`);
                }
            }
        }

        expect([...missing], 'Register these icons in landing/nuxt.config.ts').toEqual([]);
    });

    it('orders top-level Vue blocks as template, script, then style across app and landing', () => {
        const outOfOrder: string[] = [];
        for (const { file, descriptor, errors } of allSfcs) {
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

    it('enforces <script setup lang="ts"> with no Options API and no per-instance defineAsyncComponent()', () => {
        const violations: string[] = [];
        for (const { file, descriptor } of allSfcs) {
            if (descriptor.script && descriptor.script.lang !== 'ts') {
                violations.push(`${file}: <script> must use lang="ts"`);
            }
            if (descriptor.scriptSetup && descriptor.scriptSetup.lang !== 'ts') {
                violations.push(`${file}: <script setup> must use lang="ts"`);
            }
            if (descriptor.script && !descriptor.scriptSetup) {
                violations.push(`${file}: use Composition API <script setup lang="ts"> instead of plain <script>`);
            }
            if (scriptHasDefaultExport(descriptor.script?.content)) {
                violations.push(`${file}: forbid Options API export default in <script>`);
            }
            if (scriptSetupCallsDefineAsyncComponent(descriptor.scriptSetup?.content)) {
                violations.push(
                    `${file}: hoist defineAsyncComponent() out of <script setup> into a companion <script lang="ts"> or module so instances share resolvedComp`,
                );
            }
        }

        expect(violations).toEqual([]);
    });

    it('requires scoped or module styles on every Vue SFC <style> block', () => {
        const unscoped: string[] = [];
        for (const { file, descriptor } of allSfcs) {
            for (const style of descriptor.styles) {
                if (!style.scoped && !style.module) {
                    unscoped.push(`${file}:${style.loc.start.line}`);
                }
            }
        }

        expect(
            unscoped,
            'Use <style scoped> (with :global(...) for teleported targets) or import global stylesheets from app/assets/css/.',
        ).toEqual([]);
    });

    it('enforces Vue template hard rules across app and landing SFCs', () => {
        const missingVForKey: string[] = [];
        const vIfWithVFor: string[] = [];
        const unsafeHtmlOrText: string[] = [];
        const vModelOnProp: string[] = [];
        const duplicateAttrs: string[] = [];
        const staticRadioNames: string[] = [];
        const templateTypeEscapes: string[] = [];

        for (const { file, descriptor } of allSfcs) {
            const found = collectTemplateHardRuleViolations(file, descriptor);
            missingVForKey.push(...found.missingVForKey);
            vIfWithVFor.push(...found.vIfWithVFor);
            unsafeHtmlOrText.push(...found.unsafeHtmlOrText);
            vModelOnProp.push(...found.vModelOnProp);
            duplicateAttrs.push(...found.duplicateAttrs);
            staticRadioNames.push(...found.staticRadioNames);
            templateTypeEscapes.push(...found.templateTypeEscapes);
        }

        expect(missingVForKey, 'Every v-for (including <template v-for>) must declare :key on the v-for element.').toEqual([]);
        expect(vIfWithVFor, 'Never combine v-if and v-for on the same element.').toEqual([]);
        expect(unsafeHtmlOrText, 'Avoid v-html and v-text in SFC templates.').toEqual([]);
        expect(vModelOnProp, 'Never bind v-model directly to a prop; use defineModel() or computed get/set.').toEqual([]);
        expect(duplicateAttrs, 'Remove duplicate attributes/bindings on template elements.').toEqual([]);
        expect(staticRadioNames, 'Use Vue useId() for dynamic radio group :name to prevent cross-tab collisions.').toEqual([]);
        expect(templateTypeEscapes, 'Do not use non-null assertions (!) or type assertions (as T) in Vue SFC templates.').toEqual([]);
    });

    it('detects template hard-rule violations in synthetic SFC fixtures', () => {
        const fixture = [
            '<template>',
            '    <div v-for="item in items">{{ item }}</div>',
            '    <div v-for="item in items" :key="item" v-if="item">{{ item }}</div>',
            '    <div v-html="raw" />',
            '    <UInput v-model="modelProp" />',
            '    <div class="a" class="b" />',
            '    <URadioGroup name="static-group" />',
            '    <div :data-id="sessions[id]!" @click="emit(\'pick\', $event as TKind)" />',
            '</template>',
            '<script setup lang="ts">',
            'const {modelProp} = defineProps<{modelProp: string}>();',
            'const AsyncChild = defineAsyncComponent(() => import("./Child.vue"));',
            '</script>',
        ].join('\n');
        const { descriptor } = parse(fixture, { filename: 'fixture.vue', sourceMap: false });
        const found = collectTemplateHardRuleViolations('fixture.vue', descriptor);

        expect(found.missingVForKey).toHaveLength(1);
        expect(found.vIfWithVFor).toHaveLength(1);
        expect(found.unsafeHtmlOrText).toHaveLength(1);
        expect(found.vModelOnProp).toHaveLength(1);
        expect(found.duplicateAttrs).toHaveLength(1);
        expect(found.staticRadioNames).toHaveLength(1);
        expect(found.templateTypeEscapes).toHaveLength(2);
        expect(scriptSetupCallsDefineAsyncComponent(descriptor.scriptSetup?.content)).toBe(true);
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
