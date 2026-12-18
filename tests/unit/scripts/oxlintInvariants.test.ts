import { describe, it } from 'vitest';
import { RuleTester } from 'oxlint/plugins-dev';

const plugin = (await import(new URL('../../../oxlint-plugin-invariants.mjs', import.meta.url).href)).default;
const rules: Record<string, Parameters<RuleTester['run']>[1]> = plugin.rules;
RuleTester.describe = describe;
RuleTester.it = it;
const tester = new RuleTester({ cwd: process.cwd() });

const SAVE_DOCUMENT_MEMBER_MESSAGE =
    'Member-style saveDocument() calls are forbidden in production source regardless of receiver. Write PDFs through pdf-page-ops and the free-function document-store save.';
const ANNOTATION_STORAGE_MESSAGE =
    'Forbidden legacy annotationStorage member access (serializable, modifiedIds, resetModified, or resetModifiedIds) matched in source text (including scripts and comments) on annotationStorage or a recognized assignment alias. The EVB annotation store owns annotation state.';

tester.run('pdfjs-read-only-surface', rules['pdfjs-read-only-surface']!, {
    valid: [
        { code: 'saveDocument(doc, {expected: 2});', filename: 'packages/document-store/fixture.ts' },
        { code: 'document.saveDocument();', filename: 'scripts/generate-interop-corpus.mjs' },
        { code: 'pdfDocument.saveDocument();', filename: 'tests/unit/fixture.test.ts' },
        { code: '// pdfDocument.saveDocument();', filename: 'app/fixture.ts' },
    ],
    invalid: [
        { code: 'pdfDocument.saveDocument();', filename: 'app/fixture.ts' },
        { code: 'state.pdfDoc.value?.saveDocument();', filename: 'electron/fixture.ts' },
        { code: '(await getDocument({data}).promise).saveDocument();', filename: 'landing/fixture.ts' },
        { code: "pdfDocument['saveDocument']();", filename: 'app/fixture.ts' },
        { code: 'unrelatedStore.saveDocument();', filename: 'packages/document-store/fixture.ts' },
    ].map((fixture) => ({
        ...fixture,
        errors: [{ message: SAVE_DOCUMENT_MEMBER_MESSAGE }],
    })),
});

tester.run('annotation-storage-public-access', rules['annotation-storage-public-access']!, {
    valid: [
        { code: "annotationStorage.getValue('id', {});", filename: 'app/fixture.ts' },
        { code: 'otherStorage.serializable;', filename: 'app/fixture.ts' },
        { code: 'annotationStorage.serializable;', filename: 'tests/unit/fixture.test.ts' },
        { code: 'const store = getStore(); store.modifiedIds;', filename: 'scripts/fixture.mjs' },
    ],
    invalid: [
        { code: 'const data = annotationStorage.serializable;', filename: 'app/fixture.ts' },
        { code: 'const ids = doc.annotationStorage?.modifiedIds;', filename: 'electron/fixture.ts' },
        { code: "annotationStorage['resetModified']();", filename: 'packages/fixture.ts' },
        { code: 'doc.annotationStorage.resetModifiedIds();', filename: 'scripts/fixture.mjs' },
        { code: 'const store = doc.annotationStorage; store.modifiedIds;', filename: 'app/fixture.ts' },
        { code: 'const store = doc?.annotationStorage; store?.resetModified();', filename: 'landing/fixture.ts' },
        { code: '// annotationStorage.serializable stays forbidden in raw text', filename: 'server/fixture.ts' },
    ].map((fixture) => ({
        ...fixture,
        errors: [{ message: ANNOTATION_STORAGE_MESSAGE }],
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
            filename: 'packages/wasm-runtime/nativeWasmTool.ts',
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

tester.run('ts-no-unsafe-type-escapes', rules['ts-no-unsafe-type-escapes']!, {
    valid: [
        {
            code: 'const parsed: unknown = JSON.parse(raw); const other = JSON.parse(raw) as unknown;',
            filename: 'app/utils/fixture.ts',
        },
        {
            code: 'const payload = (await response.json()) as unknown;',
            filename: 'scripts/fixture.ts',
        },
        {
            code: 'let flag: boolean = false; flag = true;',
            filename: 'electron/fixture.ts',
        },
        {
            code: 'try { work(); } catch (error) { if (error instanceof Error) { log(error.message); } }',
            filename: 'packages/contracts/fixture.ts',
        },
        {
            code: 'type TCallback = () => void | Promise<void>; type TAsync = () => Promise<void> | void;',
            filename: 'packages/contracts/fixture.ts',
        },
        {
            code: 'const fake = {} as unknown as IFoo; const bad = x as never;',
            filename: 'tests/unit/fixture.test.ts',
        },
    ],
    invalid: [
        {
            code: 'const x = value as unknown as IFoo;',
            filename: 'app/utils/fixture.ts',
            errors: 1,
        },
        {
            code: 'const x = value as any as IFoo;',
            filename: 'electron/fixture.ts',
            errors: 1,
        },
        {
            code: 'call(arg as never);',
            filename: 'electron/platform-ipc/fixture.ts',
            errors: 1,
        },
        {
            code: 'call(...(args as never[]));',
            filename: 'electron/platform-ipc/fixture.ts',
            errors: 1,
        },
        {
            code: 'const data = JSON.parse(raw) as IFoo;',
            filename: 'packages/scan-cleanup/core/fixture.ts',
            errors: 1,
        },
        {
            code: 'async function load(res: Response) { return (await res.json()) as IFoo; }',
            filename: 'scripts/fixture.ts',
            errors: 1,
        },
        {
            code: 'let ready = false as boolean;',
            filename: 'electron/fixture.ts',
            errors: 1,
        },
        {
            code: 'try { work(); } catch (error) { const code = (error as NodeJS.ErrnoException).code; }',
            filename: 'packages/node-runtime/fixture.ts',
            errors: 1,
        },
        {
            code: 'type THandler = () => boolean | void;',
            filename: 'electron/fixture.ts',
            errors: 1,
        },
        {
            code: 'type TCleanup = () => Promise<IOutcome | void>;',
            filename: 'packages/scan-cleanup/core/fixture.ts',
            errors: 1,
        },
        {
            code: 'enum EStatus { Ready = "ready" }',
            filename: 'packages/contracts/fixture.ts',
            errors: 1,
        },
    ],
});

tester.run('ts-no-redundant-inline-type-predicate', rules['ts-no-redundant-inline-type-predicate']!, {
    valid: [
        {
            code: 'const items = values.filter((value) => value !== null);',
            filename: 'app/utils/fixture.ts',
        },
        {
            code: 'const items = entries.filter((entry): entry is [string, number] => entry[1] !== undefined);',
            filename: 'packages/contracts/fixture.ts',
        },
        {
            code: 'const items = values.filter((value): value is string => value !== null);',
            filename: 'tests/unit/fixture.test.ts',
        },
    ],
    invalid: [
        {
            code: 'const items = values.filter((value): value is string => value !== null);',
            filename: 'app/utils/fixture.ts',
            errors: 1,
        },
        {
            code: 'const items = values.filter((value): value is string => typeof value === "string");',
            filename: 'packages/contracts/fixture.ts',
            errors: 1,
        },
        {
            code: 'const hit = values.find((value): value is WebAssembly.Memory => value instanceof WebAssembly.Memory);',
            filename: 'packages/node-runtime/fixture.ts',
            errors: 1,
        },
        {
            code: 'const ok = values.every((value): value is number => typeof value === "number" && Number.isFinite(value));',
            filename: 'electron/fixture.ts',
            errors: 1,
        },
        {
            code: 'const markups = entities.filter((entity): entity is IMarkup => entity.kind === "text-markup");',
            filename: 'app/modules/pdf-viewer/fixture.ts',
            errors: 1,
        },
        {
            code: 'const lines = values.filter((value): value is string => Boolean(value?.trim()));',
            filename: 'app/components/Fixture.ts',
            errors: 1,
        },
    ],
});

tester.run('ts-no-async-message-listener', rules['ts-no-async-message-listener']!, {
    valid: [
        {
            code: 'port.on("message", (msg) => { void handleMessage(msg).catch(reportError); });',
            filename: 'electron/fixture.ts',
        },
        {
            code: 'port.on("message", async (msg) => { await handleMessage(msg); });',
            filename: 'tests/unit/fixture.test.ts',
        },
    ],
    invalid: [
        {
            code: 'port.on("message", async (msg) => { await handleMessage(msg); });',
            filename: 'electron/features/ocr/main/fixture.ts',
            errors: 1,
        },
        {
            code: 'port.once("message", async function (msg) { await handleMessage(msg); });',
            filename: 'electron/native-tools/fixture.ts',
            errors: 1,
        },
    ],
});

tester.run('no-legacy-eslint-disable', rules['no-legacy-eslint-disable']!, {
    valid: [
        {
            code: '// oxlint-disable-next-line no-control-regex\nconst x = 1;',
            filename: 'app/fixture.ts',
        },
        {
            code: 'const text = "eslint-disable-next-line";',
            filename: 'app/fixture.ts',
        },
    ],
    invalid: [
        {
            code: '// eslint-disable-next-line no-control-regex\nconst x = 1;',
            filename: 'electron/fixture.ts',
            errors: 1,
        },
        {
            code: '/* eslint-disable */\nconst x = 1;',
            filename: 'app/fixture.ts',
            errors: 1,
        },
    ],
});

tester.run('ts-interface-naming', rules['ts-interface-naming']!, {
    valid: [
        {
            code: 'export interface IFailureReceipt { code: string; }',
            filename: 'packages/contracts/fixture.ts',
        },
        {
            code: 'declare module "vue" { export interface ComponentCustomProperties { a: string; } }',
            filename: 'landing/app/types/fixture.ts',
        },
        {
            code: 'declare module "vitest" { export interface ProvidedContext { port: number; } }',
            filename: 'tests/helpers/fixture.ts',
        },
    ],
    invalid: [
        {
            code: 'export interface FailureReceipt { code: string; }',
            filename: 'packages/contracts/diagnostics/fixture.ts',
            errors: 1,
        },
        {
            code: 'interface item { id: string; }',
            filename: 'app/utils/fixture.ts',
            errors: 1,
        },
        {
            code: 'interface FixtureShape { x: number; }',
            filename: 'tests/unit/fixture.test.ts',
            errors: 1,
        },
    ],
});

tester.run('single-renderer-app-version-owner', rules['single-renderer-app-version-owner']!, {
    valid: [
        {
            code: 'const version = useRuntimeConfig().public.appVersion;',
            filename: 'app/utils/appVersion.ts',
        },
        {
            code: 'const version = useRuntimeConfig().public.appVersion;',
            filename: 'tests/unit/app/pages/aboutPage.test.ts',
        },
        {
            code: 'const siteUrl = useRuntimeConfig().public.siteUrl;',
            filename: 'app/pages/about.vue',
        },
    ],
    invalid: [
        {
            code: 'const appVersion = String(useRuntimeConfig().public.appVersion);',
            filename: 'app/pages/about.vue',
            errors: 1,
        },
        {
            code: 'const runtimeConfig = useRuntimeConfig(); const appVersion = runtimeConfig.public.appVersion;',
            filename: 'app/components/settings/SettingsContent.vue',
            errors: 1,
        },
        {
            code: 'const { appVersion } = useRuntimeConfig().public;',
            filename: 'app/components/toolbar/ToolbarAppMenu.vue',
            errors: 1,
        },
    ],
});

tester.run('worker-legacy-browser-builtins', rules['worker-legacy-browser-builtins']!, {
    valid: [
        {
            code: "import '@app/platform/legacyBrowserBuiltins';\nimport { run } from '@app/run';",
            filename: 'app/platform/browser-api/search.worker.ts',
        },
        {
            code: '/// <reference lib="webworker" />\nimport \'@app/platform/legacyBrowserBuiltins\';\nexport type T = 1;',
            filename: 'app/modules/pdf-viewer/bitmap.worker.ts',
        },
        { code: "import { run } from '@app/run';", filename: 'app/platform/browser-api/searchClient.ts' },
    ],
    invalid: [
        {
            code: "import { run } from '@app/run';\nimport '@app/platform/legacyBrowserBuiltins';",
            filename: 'app/platform/search.worker.ts',
        },
        { code: 'self.onmessage = () => {};', filename: 'app/platform/empty.worker.ts' },
        { code: "import * as builtins from '@app/platform/legacyBrowserBuiltins';", filename: 'app/platform/named.worker.ts' },
    ].map((fixture) => ({
        ...fixture,
        errors: [{ message: "A worker entry must import '@app/platform/legacyBrowserBuiltins' before its other imports." }],
    })),
});

tester.run('no-shell-identity-branching', rules['no-shell-identity-branching']!, {
    valid: [
        { code: 'if (__EVB_ANDROID_SHELL__) {}', filename: 'app/platform/androidShell.ts' },
        { code: "import {registerPlugin} from '@capacitor/core';", filename: 'app/platform/android/bridge.ts' },
        { code: '/Android/u.test(navigator.userAgent);', filename: 'app/utils/browserEngine.ts' },
        { code: 'platform.updates?.check();', filename: 'app/pages/document.ts' },
    ],
    invalid: [
        { code: 'window.Capacitor;', filename: 'app/utils/shell.ts' },
        { code: "window['Capacitor'];", filename: 'app/utils/shell.ts' },
        { code: "import('@capacitor/core');", filename: 'app/modules/shell.ts' },
        { code: 'if (__EVB_ANDROID_SHELL__) {}', filename: 'app/modules/mobile.ts' },
        { code: 'process.env.EVB_ANDROID_BUILD;', filename: 'app/pages/index.ts' },
        { code: '/Android|Linux/u.test(navigator.userAgent);', filename: 'app/components/mobile.ts' },
        { code: 'export const version = 1;', filename: 'app/components/picker.android.ts' },
    ].map((fixture) => ({
        ...fixture,
        errors: [{ message: 'Select platform capabilities at the composition root, not by shell identity.' }],
    })),
});

tester.run('no-body-mutation-observer', rules['no-body-mutation-observer']!, {
    valid: [
        { code: 'useMutationObserver(containerRef, onChange, { childList: true });', filename: 'app/components/Foo.vue' },
        { code: 'observer.observe(document.documentElement, { attributes: true });', filename: 'app/composables/useTheme.ts' },
        { code: 'useMutationObserver(document.body, onChange, { subtree: true });', filename: 'app/components/AgentationWidget.vue' },
    ],
    invalid: [
        { code: 'useMutationObserver(document.body, onChange, { subtree: true });', filename: 'app/components/Shell.vue' },
        { code: 'useMutationObserver(defaultWindow?.document.body, onChange, { subtree: true });', filename: 'app/components/Shell.vue' },
        {
            code: 'useMutationObserver(() => globalThis.document?.body, onChange, { subtree: true });',
            filename: 'app/components/Shell.vue',
        },
        { code: 'observer.observe(document.body, { childList: true, subtree: true });', filename: 'app/composables/useShell.ts' },
    ].map((fixture) => ({
        ...fixture,
        errors: [{ message: 'Do not observe document.body with MutationObserver; update shell state directly from its owner.' }],
    })),
});
