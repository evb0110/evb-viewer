import { describe, it } from 'vitest';
import { RuleTester } from 'oxlint/plugins-dev';

const plugin = (await import(new URL('../../../oxlint-plugin-invariants.mjs', import.meta.url).href)).default;
const rules: Record<string, Parameters<RuleTester['run']>[1]> = plugin.rules;
RuleTester.describe = describe;
RuleTester.it = it;
const tester = new RuleTester({ cwd: process.cwd() });

tester.run('pdfjs-read-only-surface', rules['pdfjs-read-only-surface']!, {
    valid: [
        { code: 'saveDocument(doc, {expected: 2});', filename: 'packages/document-store/fixture.ts' },
        { code: 'document.saveDocument();', filename: 'scripts/generate-interop-corpus.mjs' },
    ],
    invalid: [
        { code: 'pdfDocument.saveDocument();', filename: 'app/fixture.ts' },
        { code: 'state.pdfDoc.value?.saveDocument();', filename: 'electron/fixture.ts' },
        { code: '(await getDocument({data}).promise).saveDocument();', filename: 'landing/fixture.ts' },
    ].map((fixture) => ({
        ...fixture,
        errors: [{ message: 'PDF.js is read-only. Write PDFs through pdf-page-ops and the document store.' }],
    })),
});

const RAW_WASM_MESSAGE = 'Compile and instantiate WASM through an approved gateway.';
const WASM_DEADLINE_LOADER_MESSAGE = 'Use createNativeWasmToolLoader instead of calling a generic WASM deadline loader.';

tester.run('no-raw-wasm-instantiation', rules['no-raw-wasm-instantiation']!, {
    valid: [
        {
            code: `const memory = new WebAssembly.Memory({initial: 1});
                x instanceof WebAssembly.Module;
                x instanceof WebAssembly.Memory;
                x instanceof WebAssembly.RuntimeError;
                WebAssembly.validate(bytes);
                function inspect(exports: WebAssembly.Exports, imports: WebAssembly.Imports): WebAssembly.Module { return x; }`,
            filename: 'app/platform/browser-api/fixture.ts',
        },
        {
            code: 'const W = WebAssembly; function unrelated(W: OtherCompiler) { W.compile(bytes); }',
            filename: 'app/fixture.ts',
        },
        {
            code: 'const loader = useA ? loadA : loadB; loader(bytes);',
            filename: 'app/fixture.ts',
        },
        {
            code: 'new WebAssembly.Instance(module);',
            filename: 'packages/node-runtime/pdfPageOpsWasmRunner.ts',
        },
        {
            code: 'new WebAssembly.Module(bytes);',
            filename: 'scripts/lib/wasm-binary-abi.mjs',
        },
        {
            code: 'import {compileWasmWithDeadline} from "../browser/loadWasmWithDeadline"; compileWasmWithDeadline(url);',
            filename: 'app/platform/browser-api/browserDjvuEngine.worker.ts',
        },
        {
            code: 'import {resolveWasmUrl} from "../browser/loadWasmWithDeadline"; resolveWasmUrl(path);',
            filename: 'app/platform/browser-api/fixture.ts',
        },
        ...['tests/fixture.ts', 'packages/fixture.test.ts', 'scripts/fixture.spec.mjs', 'app/fixture.test.vue'].map((filename) => ({
            code: 'new WebAssembly.Module(bytes); loadWasmWithDeadline(url);',
            filename,
        })),
    ],
    invalid: [
        ...[
            { code: 'WebAssembly.instantiate(bytes);', filename: 'app/fixture.ts' },
            { code: 'WebAssembly.instantiateStreaming(fetch(url));', filename: 'electron/fixture.ts' },
            { code: 'WebAssembly.compile(bytes);', filename: 'packages/fixture.ts' },
            { code: 'WebAssembly.compileStreaming(fetch(url));', filename: 'server/fixture.ts' },
            { code: 'new WebAssembly.Instance(module);', filename: 'landing/fixture.ts' },
            { code: 'new WebAssembly.Module(bytes);', filename: 'scripts/fixture.mjs' },
            { code: 'new WebAssembly.Module(bytes);', filename: 'app/platform/browser-api/browserDjvuEngine.worker.ts' },
            ...[
                'const W = WebAssembly; W.instantiate(bytes);',
                'const {instantiate} = WebAssembly; instantiate(bytes);',
                'const {compile: build} = window.WebAssembly; build(bytes);',
                'globalThis.WebAssembly.instantiate(bytes);',
                'window.WebAssembly.compile(bytes);',
                'new self.WebAssembly.Module(bytes);',
                'const compile = WebAssembly["compile"]; compile(bytes);',
                'let W; W = WebAssembly; const Alias = W; new Alias.Instance(module);',
                'let instantiate; ({instantiate} = WebAssembly); instantiate(bytes);',
                'function load() { W.instantiate(bytes); } const W = WebAssembly;',
                'const instantiate = useStream ? WebAssembly.instantiateStreaming : WebAssembly.instantiate; instantiate(source);',
                'const {WebAssembly: {compile}} = globalThis; compile(bytes);',
            ].map((code) => ({ code, filename: 'app/fixture.ts' })),
        ].map((fixture) => ({ ...fixture, errors: [{ message: RAW_WASM_MESSAGE }] })),
        ...[
            'import {loadWasmWithDeadline as load} from "../browser/loadWasmWithDeadline";',
            'import {compileWasmWithDeadline} from "@app/platform/browser/loadWasmWithDeadline";',
            'loadWasmWithDeadline(arbitraryUrl);',
            'compileWasmWithDeadline(arbitraryUrl);',
            'import * as loaders from "../browser/loadWasmWithDeadline"; loaders["compileWasmWithDeadline"](arbitraryUrl);',
            'import * as loaders from "../browser/loadWasmWithDeadline"; const compile = loaders.compileWasmWithDeadline; compile(arbitraryUrl);',
            'import * as loaders from "@app/platform/browser/loadWasmWithDeadline"; const {loadWasmWithDeadline: load} = loaders; load(arbitraryUrl);',
        ].map((code) => ({
            code,
            filename: 'app/platform/browser-api/fixture.ts',
            errors: [{ message: WASM_DEADLINE_LOADER_MESSAGE }],
        })),
    ],
});

tester.run('save-to-original-boundary', rules['save-to-original-boundary']!, {
    valid: [
        {
            code: 'getDocumentFilesCapability().saveFileStructured(path);',
            filename: 'app/modules/workspace-shell/composables/document-session/createDocumentPersistence.ts',
        },
        ...[
            'files.savePdfAs(path); files.applyPdfNativeMutationsToWorkingCopy(path, mutations);',
            'typeof files.repairPdf === "function";',
            'files.savePdfData(path, data, {...options, workingCopyOnly: true});',
        ].map((code) => ({ code, filename: 'app/fixture.ts' })),
        { code: 'files.saveFileStructured(path);', filename: 'electron/fixture.ts' },
    ],
    invalid: [
        'getDocumentFilesCapability().saveFileStructured(path);',
        'const {saveFileStructured: publish} = files; publish(path);',
        'files.savePdfData(path, data);',
    ].map((code) => ({
        code,
        filename: 'app/fixture.ts',
        errors: [
            {
                message:
                    'Publish to the original through useWorkspaceSaveService; only createDocumentPersistence calls the original-write ports.',
            },
        ],
    })),
});

tester.run('no-core-correctness-timers', rules['no-core-correctness-timers']!, {
    valid: [
        {
            code: 'setTimeout(run, 10);',
            filename: 'app/modules/pdf-viewer/runtime/rendering/retry.ts',
        },
    ],
    invalid: [
        {
            code: 'setTimeout(run, 10);',
            filename: 'app/modules/pdf-viewer/runtime/viewport/wait.ts',
            errors: 1,
        },
    ],
});

const SPACE_AFTER_OPEN = "A space is required after '{'.";
const SPACE_BEFORE_CLOSE = "A space is required before '}'.";
const SINGLE_SPACE_AFTER_OPEN = "Expected a single space after '{'.";
const SINGLE_SPACE_BEFORE_CLOSE = "Expected a single space before '}'.";
const NO_SPACE_IN_EMPTY = 'There should be no space inside empty curly braces.';

tester.run('object-curly-spacing', rules['object-curly-spacing']!, {
    valid: [
        "import { renderPdfAnnotationLayer, type IPdfAnnotationLayer } from './layer';",
        "import type { Foo, Bar } from './types';",
        "import def, { a, b } from './mod';",
        "import {} from './mod';",
        "import data from './data.json' with { type: 'json' };",
        "import './side-effect';",
        "import * as ns from './mod';",
        'export { a, b };',
        "export { a, b } from './mod';",
        "export type { A, B } from './mod';",
        'export {};',
        "export * as ns from './data.json' with { type: 'json' };",
        'const obj = { a: 1, b: 2 };',
        'const empty = {};',
        'const nested = { a: { b: 1 } };',
        'const withComment = { /* c */ a: 1 /* d */ };',
        'const emptyWithComment = {/* c */};',
        'const multiline = {\n    a: 1,\n};',
        'const { a, b } = obj;',
        'const { a: { b } } = obj;',
        'const {} = obj;',
        'function f({ a }: { a: number } = { a: 1 }) {}',
        'type T = { a: number; b: string };',
        'type Empty = {};',
        'type Mapped = { [K in keyof T]: T[K] };',
        'const s = `${a}`;',
        'const fn = () => {};',
    ].map((code) => ({ code, filename: 'app/fixture.ts' })),
    invalid: [
        {
            code: "import {renderPdfAnnotationLayer, type IPdfAnnotationLayer} from './layer';",
            output: "import { renderPdfAnnotationLayer, type IPdfAnnotationLayer } from './layer';",
            errors: [{ message: SPACE_AFTER_OPEN }, { message: SPACE_BEFORE_CLOSE }],
        },
        {
            code: "import type {Foo, Bar} from './types';",
            output: "import type { Foo, Bar } from './types';",
            errors: [{ message: SPACE_AFTER_OPEN }, { message: SPACE_BEFORE_CLOSE }],
        },
        {
            code: "import def, {a, b} from './mod';",
            output: "import def, { a, b } from './mod';",
            errors: [{ message: SPACE_AFTER_OPEN }, { message: SPACE_BEFORE_CLOSE }],
        },
        {
            code: "import { } from './mod';",
            output: "import {} from './mod';",
            errors: [{ message: NO_SPACE_IN_EMPTY }],
        },
        {
            code: "import data from './data.json' with {type: 'json'};",
            output: "import data from './data.json' with { type: 'json' };",
            errors: [{ message: SPACE_AFTER_OPEN }, { message: SPACE_BEFORE_CLOSE }],
        },
        {
            code: 'export {a, b};',
            output: 'export { a, b };',
            errors: [{ message: SPACE_AFTER_OPEN }, { message: SPACE_BEFORE_CLOSE }],
        },
        {
            code: "export {type Foo, bar} from './mod';",
            output: "export { type Foo, bar } from './mod';",
            errors: [{ message: SPACE_AFTER_OPEN }, { message: SPACE_BEFORE_CLOSE }],
        },
        {
            code: 'export { };',
            output: 'export {};',
            errors: [{ message: NO_SPACE_IN_EMPTY }],
        },
        {
            code: "export * as ns from './data.json' with {type: 'json'};",
            output: "export * as ns from './data.json' with { type: 'json' };",
            errors: [{ message: SPACE_AFTER_OPEN }, { message: SPACE_BEFORE_CLOSE }],
        },
        {
            code: 'const obj = {a: 1, b: 2};',
            output: 'const obj = { a: 1, b: 2 };',
            errors: [{ message: SPACE_AFTER_OPEN }, { message: SPACE_BEFORE_CLOSE }],
        },
        {
            code: 'const nested = {a: {b: 1}};',
            output: 'const nested = { a: { b: 1 } };',
            errors: [
                { message: SPACE_AFTER_OPEN },
                { message: SPACE_AFTER_OPEN },
                { message: SPACE_BEFORE_CLOSE },
                { message: SPACE_BEFORE_CLOSE },
            ],
        },
        {
            code: 'const {a: {b}} = obj;',
            output: 'const { a: { b } } = obj;',
            errors: [
                { message: SPACE_AFTER_OPEN },
                { message: SPACE_AFTER_OPEN },
                { message: SPACE_BEFORE_CLOSE },
                { message: SPACE_BEFORE_CLOSE },
            ],
        },
        {
            code: 'const objWithEmpty = {a: {}, b: () => {}};',
            output: 'const objWithEmpty = { a: {}, b: () => {} };',
            errors: [{ message: SPACE_AFTER_OPEN }, { message: SPACE_BEFORE_CLOSE }],
        },
        {
            code: "import def, { } from './mod';",
            output: "import def, {} from './mod';",
            errors: [{ message: NO_SPACE_IN_EMPTY }],
        },
        {
            code: "export { } from './mod';",
            output: "export {} from './mod';",
            errors: [{ message: NO_SPACE_IN_EMPTY }],
        },
        {
            code: "import data from './data.json' with { };",
            output: "import data from './data.json' with {};",
            errors: [{ message: NO_SPACE_IN_EMPTY }],
        },
        {
            code: 'const mixedStart = {a: 1\n};',
            output: 'const mixedStart = { a: 1\n};',
            errors: [{ message: SPACE_AFTER_OPEN }],
        },
        {
            code: 'const mixedEnd = {\n    a: 1};',
            output: 'const mixedEnd = {\n    a: 1 };',
            errors: [{ message: SPACE_BEFORE_CLOSE }],
        },
        {
            code: 'const {a, b} = obj;',
            output: 'const { a, b } = obj;',
            errors: [{ message: SPACE_AFTER_OPEN }, { message: SPACE_BEFORE_CLOSE }],
        },
        {
            code: 'function f({a}: {a: number} = {a: 1}) {}',
            output: 'function f({ a }: { a: number } = { a: 1 }) {}',
            errors: [
                { message: SPACE_AFTER_OPEN },
                { message: SPACE_BEFORE_CLOSE },
                { message: SPACE_AFTER_OPEN },
                { message: SPACE_BEFORE_CLOSE },
                { message: SPACE_AFTER_OPEN },
                { message: SPACE_BEFORE_CLOSE },
            ],
        },
        {
            code: 'type Mapped = {[K in keyof T]: T[K]};',
            output: 'type Mapped = { [K in keyof T]: T[K] };',
            errors: [{ message: SPACE_AFTER_OPEN }, { message: SPACE_BEFORE_CLOSE }],
        },
        {
            code: 'const extra = {  a: 1  };',
            output: 'const extra = { a: 1 };',
            errors: [{ message: SINGLE_SPACE_AFTER_OPEN }, { message: SINGLE_SPACE_BEFORE_CLOSE }],
        },
        {
            code: 'const empty = { };',
            output: 'const empty = {};',
            errors: [{ message: NO_SPACE_IN_EMPTY }],
        },
        {
            code: 'const withComment = {/* c */ a: 1 /* d */};',
            output: 'const withComment = { /* c */ a: 1 /* d */ };',
            errors: [{ message: SPACE_AFTER_OPEN }, { message: SPACE_BEFORE_CLOSE }],
        },
    ].map((fixture) => ({ ...fixture, filename: 'app/fixture.ts' })),
});

tester.run('vue-setup-props-integrity', rules['vue-setup-props-integrity']!, {
    valid: [
        {
            code: 'const {isActive, isRenderActive = undefined} = defineProps<{isActive: boolean; isRenderActive?: boolean}>(); const shown = computed(() => isRenderActive ?? isActive); watch(() => isActive, () => {});',
            filename: 'app/components/Fixture.ts',
        },
        {
            code: 'const props = defineProps<{count: number}>(); watch(() => props.count, () => {});',
            filename: 'app/components/Fixture.ts',
        },
    ],
    invalid: [
        {
            code: 'const {isActive, isRenderActive = isActive} = defineProps<{isActive: boolean; isRenderActive?: boolean}>();',
            filename: 'app/components/Fixture.ts',
            errors: 1,
        },
        {
            code: 'const {count} = defineProps<{count: number}>(); watch(count, () => {});',
            filename: 'app/components/Fixture.ts',
            errors: 1,
        },
        {
            code: 'const props = defineProps<{count: number}>(); watch(props.count, () => {});',
            filename: 'app/components/Fixture.ts',
            errors: 1,
        },
        {
            code: 'const {load} = defineProps<{load?: () => void}>(); if (load) { watch(page, () => {}); }',
            filename: 'app/components/Fixture.ts',
            errors: 1,
        },
        {
            code: 'const {selection = undefined} = defineProps<{selection?: string}>(); const hasSelection = selection !== undefined;',
            filename: 'app/components/Fixture.ts',
            errors: 1,
        },
    ],
});

tester.run('vue-computed-purity', rules['vue-computed-purity']!, {
    valid: [
        {
            code: 'const list = computed(() => { const out = [...items.value]; out.sort(); return out; });',
            filename: 'app/composables/fixture.ts',
        },
        {
            code: 'const slots = useSlots(); function check() { return slots.default != null; }',
            filename: 'app/components/Fixture.ts',
        },
    ],
    invalid: [
        {
            code: 'const slots = useSlots(); const hasDefault = computed(() => slots.default != null);',
            filename: 'app/components/Fixture.ts',
            errors: 1,
        },
        {
            code: 'let seen = 0; const value = computed(() => { seen += 1; return seen; });',
            filename: 'app/composables/fixture.ts',
            errors: 1,
        },
        {
            code: 'const map = new Map<string, number>(); const value = computed(() => { map.set("a", 1); return map.size; });',
            filename: 'app/composables/fixture.ts',
            errors: 1,
        },
        {
            code: 'const title = computed(() => document.querySelector(".label")?.textContent ?? "");',
            filename: 'app/components/Fixture.ts',
            errors: 1,
        },
    ],
});

tester.run('vue-reactivity-integrity', rules['vue-reactivity-integrity']!, {
    valid: [
        {
            code: 'const state = shallowRef<number | null>(null); const exposed = shallowReadonly(state);',
            filename: 'app/composables/fixture.ts',
        },
        {
            code: 'const key: InjectionKey<number> = Symbol("k"); provide(key, 1); inject(key);',
            filename: 'app/composables/fixture.ts',
        },
        {
            code: 'const viewer = shallowRef<IPdfViewerExpose | null>(null);',
            filename: 'app/composables/fixture.ts',
        },
        {
            code: 'const active = computed(() => getScanCleanupPageOverride(settings.pageOverrides, page, settings.pageOverrideDefaults));',
            filename: 'app/composables/fixture.ts',
        },
    ],
    invalid: [
        {
            code: 'const state = shallowRef<number | null>(null); const exposed = readonly(state);',
            filename: 'app/composables/fixture.ts',
            errors: 1,
        },
        {
            code: 'const snap = computed(() => 1); const exposed = readonly(snap);',
            filename: 'app/composables/fixture.ts',
            errors: 1,
        },
        {
            code: 'const runtime = reactive(useDocumentPageSourceRuntime());',
            filename: 'app/components/Fixture.ts',
            errors: 1,
        },
        {
            code: 'provide("raw-key", 1);',
            filename: 'app/components/Fixture.ts',
            errors: 1,
        },
        {
            code: 'const viewer = ref<IPdfViewerExpose | null>(null);',
            filename: 'app/composables/fixture.ts',
            errors: 1,
        },
        {
            code: 'const active = computed(() => getScanCleanupPageOverride(settings.pageOverrides, page));',
            filename: 'app/composables/fixture.ts',
            errors: 1,
        },
    ],
});

tester.run('vue-lifecycle-and-scope', rules['vue-lifecycle-and-scope']!, {
    valid: [
        {
            code: 'watch(source, async (value, _prev, onCleanup) => { let cancelled = false; onCleanup(() => { cancelled = true; }); await work(value); if (!cancelled) done(); });',
            filename: 'app/composables/fixture.ts',
        },
        {
            code: 'watch(source, async (value) => { onWatcherCleanup(() => {}); await work(value); });',
            filename: 'app/composables/fixture.ts',
        },
        {
            code: 'watch(source, () => { measure(); }, {flush: "post"});',
            filename: 'app/composables/fixture.ts',
        },
        {
            code: 'export function useKeys() { useEventListener(defaultWindow, "keydown", handler); }',
            filename: 'app/composables/useKeys.ts',
        },
        {
            code: 'export default defineNuxtPlugin((nuxtApp) => { const cleanup = () => {}; import.meta.hot?.dispose(cleanup); nuxtApp.vueApp.onUnmount(cleanup); });',
            filename: 'app/plugins/fixture.client.ts',
        },
    ],
    invalid: [
        {
            code: 'watch(source, async (value) => { await work(value); });',
            filename: 'app/composables/fixture.ts',
            errors: 1,
        },
        {
            code: 'watch(source, () => { void nextTick(measure); }, {flush: "post"});',
            filename: 'app/composables/fixture.ts',
            errors: 1,
        },
        {
            code: 'const favorites = useLocalStorage("favs", []);',
            filename: 'app/composables/fixture.ts',
            errors: 1,
        },
        {
            code: 'onMounted(() => { useEventListener(defaultWindow, "resize", onResize); });',
            filename: 'app/components/Fixture.ts',
            errors: 1,
        },
        {
            code: 'export function useKeys() { useEventListener(window, "keydown", handler); }',
            filename: 'app/composables/useKeys.ts',
            errors: 1,
        },
        {
            code: 'export function keepFocus(items: () => unknown) { watch(items, () => {}); }',
            filename: 'app/utils/menuFocus.ts',
            errors: 1,
        },
        {
            code: 'export default defineNuxtPlugin(() => { import.meta.hot?.dispose(() => {}); });',
            filename: 'app/plugins/fixture.client.ts',
            errors: 1,
        },
    ],
});
